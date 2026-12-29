//! SRP-6a as HomeKit uses it (RFC 5054's 3072-bit group with SHA-512):
//! the controller shows that it knows the setup code, and the accessory
//! that it does, without either sending it.

use crypto_bigint::modular::{FixedMontyForm, FixedMontyParams};
use crypto_bigint::{Encoding, Odd, U512, U3072, Uint};
use ring::digest::{SHA512, digest};

const N: U3072 = U3072::from_be_hex(concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E08",
    "8A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B",
    "302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9",
    "A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE6",
    "49286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8",
    "FD24CF5F83655D23DCA3AD961C62F356208552BB9ED529077096966D",
    "670C354E4ABC9804F1746C08CA18217C32905E462E36CE3BE39E772C",
    "180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718",
    "3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D",
    "04507A33A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7D",
    "B3970F85A6E1E4C7ABF5AE8CDB0933D71E8C94E04A25619DCEE3D226",
    "1AD2EE6BF12FFA06D98A0864D87602733EC86A64521F2B18177B200C",
    "BBE117577A615D6C770988C0BAD946E208E24FA074E5AB3143DB5BFC",
    "E0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF"
));
/// How long a number of the group is.
const LENGTH: usize = 384;
const USER: &str = "Pair-Setup";

type Number = FixedMontyForm<{ U3072::LIMBS }>;

fn hash(parts: &[&[u8]]) -> [u8; 64] {
    let mut out = [0; 64];
    out.copy_from_slice(digest(&SHA512, &parts.concat()).as_ref());
    out
}

struct Group {
    params: FixedMontyParams<{ U3072::LIMBS }>,
    g: Number,
    /// The hash of N and g.
    k: Number,
}

impl Group {
    fn new() -> Option<Self> {
        let params = FixedMontyParams::new_vartime(Odd::new(N).into_option()?);
        let small = |n: u8| {
            let mut bytes = [0; LENGTH];
            bytes[LENGTH - 1] = n;
            bytes
        };
        let g = Number::new(&U3072::from_u8(5), &params);
        let k = U512::from_be_bytes(hash(&[&N.to_be_bytes(), &small(5)]).into());
        let k = Number::new(&k.resize(), &params);
        Some(Self { params, g, k })
    }

    /// The number of up to [`LENGTH`] bytes, if it isn't a multiple of N.
    fn number(&self, bytes: &[u8]) -> Option<Number> {
        let from = LENGTH.checked_sub(bytes.len())?;
        let mut whole = [0; LENGTH];
        whole[from..].copy_from_slice(bytes);
        let number = Number::new(&U3072::from_be_bytes(whole.into()), &self.params);
        (number.retrieve() != U3072::ZERO).then_some(number)
    }
}

fn bytes(number: &Number) -> [u8; LENGTH] {
    number.retrieve().to_be_bytes().into()
}

fn int(hash: [u8; 64]) -> U512 {
    U512::from_be_bytes(hash.into())
}

/// The hash of the salt and the setup code.
fn secret(salt: &[u8], code: &str) -> U512 {
    let login = hash(&[format!("{USER}:{code}").as_bytes()]);
    int(hash(&[salt, &login]))
}

/// What shows that whoever says it has the key.
fn proof(salt: &[u8], ours: &[u8], theirs: &[u8], key: &[u8; 64]) -> [u8; 64] {
    let (mut group, g) = (hash(&[&N.to_be_bytes()]), hash(&[&[5]]));
    group.iter_mut().zip(g).for_each(|(n, g)| *n ^= g);
    let user = hash(&[USER.as_bytes()]);
    hash(&[&group, &user, salt, ours, theirs, key])
}

/// The controller, once it has the accessory's salt and number.
pub(crate) struct Client {
    pub public: [u8; LENGTH],
    pub proof: [u8; 64],
    pub key: [u8; 64],
}

impl Client {
    /// `None` if the accessory's number can't be one.
    pub fn new(code: &str, salt: &[u8], theirs: &[u8], ours: [u8; 16]) -> Option<Self> {
        let group = Group::new()?;
        // aiohomekit keeps the salt as a number: of 16 bytes at least.
        let start = salt.iter().position(|b| *b != 0).unwrap_or(salt.len());
        let mut padded = vec![0; 16usize.saturating_sub(salt.len() - start)];
        padded.extend(&salt[start..]);
        let ours = Uint::<{ crypto_bigint::U128::LIMBS }>::from_be_bytes(ours.into());
        let public = bytes(&group.g.pow(&ours));
        let x = secret(&padded, code);
        let mix = int(hash(&[&public, theirs]));
        let base = group.number(theirs)? - group.k * group.g.pow(&x);
        let shared = base.pow(&ours) * base.pow(&mix).pow(&x);
        let key = hash(&[&bytes(&shared)]);
        let proof = proof(&padded, &public, theirs, &key);
        Some(Self { public, proof, key })
    }

    /// Whether the accessory has the same key.
    pub fn agrees(&self, theirs: &[u8]) -> bool {
        let expected = hash(&[&self.public, &self.proof, &self.key]);
        // Compared as numbers: one may leave out leading zeros.
        let short = |b: &[u8]| b.iter().position(|b| *b != 0).unwrap_or(b.len());
        theirs[short(theirs)..] == expected[short(&expected)..]
    }
}

#[cfg(test)]
pub(crate) fn modulus() -> [u8; LENGTH] {
    N.to_be_bytes().into()
}

/// The accessory, which knows the setup code.
pub(crate) struct Server {
    salt: [u8; 16],
    verifier: Number,
    ours: Uint<{ crypto_bigint::U128::LIMBS }>,
    pub public: [u8; LENGTH],
}

impl Server {
    pub fn new(code: &str, salt: [u8; 16], ours: [u8; 16]) -> Option<Self> {
        let group = Group::new()?;
        let ours = Uint::from_be_bytes(ours.into());
        let verifier = group.g.pow(&secret(&salt, code));
        let public = bytes(&(group.k * verifier + group.g.pow(&ours)));
        Some(Self {
            salt,
            verifier,
            ours,
            public,
        })
    }

    /// The key, and its own proof if the controller's is right.
    /// With a number that is no public key anyone would agree: `None`.
    pub fn agree(&self, theirs: &[u8], shown: &[u8]) -> Option<([u8; 64], [u8; 64])> {
        let number = Group::new()?.number(theirs)?;
        let mix = int(hash(&[&bytes(&number), &self.public]));
        let shared = (number * self.verifier.pow(&mix)).pow(&self.ours);
        let key = hash(&[&bytes(&shared)]);
        let expected = proof(&self.salt, theirs, &self.public, &key);
        (shown == expected).then(|| (key, hash(&[theirs, &expected, &key])))
    }
}

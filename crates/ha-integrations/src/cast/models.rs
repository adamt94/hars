//! What is known of a device before it is connected to: where it is, and
//! the models whose kind and maker needn't be asked (`CAST_TYPES`).

use super::status::CastType;
use super::uuid::Uuid;

/// Where a device is reached: PyChromecast's `HostServiceInfo` and
/// `MDNSServiceInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The mDNS instance's name; `None` for a host the entry names.
    pub instance: Option<String>,
    pub host: String,
    pub port: u16,
}

/// The port of a device itself; a group has another.
pub const PORT: u16 = 8009;
pub const GOOGLE: &str = "Google Inc.";
pub const UNKNOWN_MODEL: &str = "Unknown model name";
pub const UNKNOWN_MAKER: &str = "Unknown manufacturer";

/// A device's kind and maker.
pub type Kind = (CastType, String);

/// `CastInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub uuid: Uuid,
    pub name: Option<String>,
    pub model: String,
    /// `None`: to be asked of the device.
    pub kind: Option<Kind>,
}

const AUDIO: CastType = CastType::Audio;
const CAST: CastType = CastType::Cast;

const MODELS: &[(&str, CastType, &str)] = &[
    ("chromecast audio", AUDIO, GOOGLE),
    ("chromecast", CAST, GOOGLE),
    ("chromecast hd", CAST, GOOGLE),
    ("chromecast ultra", CAST, GOOGLE),
    ("eureka dongle", CAST, GOOGLE),
    ("google cast group", CastType::Group, GOOGLE),
    ("google home mini", AUDIO, GOOGLE),
    ("google home", AUDIO, GOOGLE),
    ("google nest hub max", CAST, GOOGLE),
    ("google nest hub", CAST, GOOGLE),
    ("google nest mini", AUDIO, GOOGLE),
    ("nest audio", AUDIO, GOOGLE),
    ("nest wifi point", AUDIO, GOOGLE),
    ("bravia 4k vh2", CAST, "Sony"),
    ("bravia 4k vh21", CAST, "Sony"),
    ("bose smart ultra soundbar", AUDIO, "Bose"),
    ("c4a", AUDIO, "Sony"),
    ("jbl link 10", AUDIO, "JBL"),
    ("jbl link 20", AUDIO, "JBL"),
    ("jbl link 300", AUDIO, "JBL"),
    ("jbl link 500", AUDIO, "JBL"),
    (
        "jbl link portable",
        AUDIO,
        "HARMAN International Industries",
    ),
    ("lenovocd-24502f", AUDIO, "LENOVO"),
    ("lenovo smart display 7", CAST, "LENOVO"),
    ("lenovo smart display 10", CAST, "LENOVO"),
    ("lg wk7 thinq speaker", AUDIO, "LG"),
    ("marshall stanmore ii", AUDIO, "Marshall"),
    ("mitv-mssp2", CAST, "Xiaomi"),
    ("pioneer vsx-831", AUDIO, "Pioneer"),
    ("pioneer vsx-1131", AUDIO, "Pioneer"),
    ("pioneer vsx-lx305", AUDIO, "Pioneer"),
    ("shield android tv", CAST, "NVIDIA"),
    (
        "smart soundbar 10",
        AUDIO,
        "Canton Elektronik GmbH + Co. KG",
    ),
    ("stream tv", CAST, "wnc"),
    ("svs pro soundbase", AUDIO, "SVS"),
    ("tpm191e", CAST, "Philips"),
    ("v705-h3", CAST, "Vizio"),
    ("d24f-j09", CAST, "Vizio"),
];

/// `CAST_TYPES[model]`.
pub fn kind(model: &str) -> Option<Kind> {
    let model = model.to_lowercase();
    MODELS
        .iter()
        .find(|(name, ..)| *name == model)
        .map(|(_, cast_type, maker)| (*cast_type, (*maker).to_owned()))
}

/// The kind of what mDNS says is at `port`: anything on another port than
/// a device's is a group.
pub fn kind_at(port: u16, model: &str) -> Option<Kind> {
    match port {
        PORT => kind(model),
        _ => Some((CastType::Group, GOOGLE.to_owned())),
    }
}

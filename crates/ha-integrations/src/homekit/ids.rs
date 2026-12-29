//! The numbers that controllers know accessories and their parts by. They
//! never change, so they are kept (`aidmanager.py`, `iidmanager.py`).

use crate::hap::served::Numbers;
use ha_core::storage::{Store, StoreError};
use ha_registry::Entity;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// `ACCESSORY_INFORMATION_SERVICE`: always number 1.
const INFORMATION: &str = "3E";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(super) struct Allocations<T> {
    #[serde(default)]
    allocations: T,
}

/// Accessories by the unique id of their entity, or without one by its
/// entity id.
#[derive(Debug, Default)]
pub(super) struct Aids {
    pub kept: Allocations<BTreeMap<String, u64>>,
    used: HashSet<u64>,
    pub changed: bool,
}

/// By accessory, then `SERVICE_name_CHARACTERISTIC_name`.
type Parts = BTreeMap<String, BTreeMap<String, u64>>;

#[derive(Debug, Default)]
pub(super) struct Iids {
    pub kept: Allocations<Parts>,
    /// The highest given to each accessory.
    last: BTreeMap<u64, u64>,
    pub changed: bool,
}

fn fnv1a(text: &str) -> u64 {
    let hash = text.bytes().fold(0x811c_9dc5_u32, |hash, b| {
        (hash ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    hash.into()
}

pub(super) fn aid_store(config: &Path, entry_id: &str) -> Store {
    Store::new(config, format!("homekit.{entry_id}.aids"), 1, 1, false)
}

pub(super) fn iid_store(config: &Path, entry_id: &str) -> Store {
    Store::new(config, format!("homekit.{entry_id}.iids"), 2, 1, false)
}

/// `get_system_unique_id`.
fn unique_key(entity_id: &str, row: &Entity, unique: &serde_json::Value) -> String {
    let domain = entity_id.split('.').next().unwrap_or_default();
    let unique = ha_core::py::str_json(unique);
    format!("{}.{domain}.{unique}", row.platform)
}

impl Aids {
    pub fn load(store: &Store) -> Result<Self, StoreError> {
        let kept: Allocations<BTreeMap<String, u64>> = store.load()?.unwrap_or_default();
        let used = kept.allocations.values().copied().collect();
        Ok(Self {
            kept,
            used,
            changed: false,
        })
    }

    /// Whether the entity has a number.
    pub fn has(&self, entity_id: &str, row: Option<&Entity>) -> bool {
        let all = &self.kept.allocations;
        let of = |unique: &serde_json::Value| {
            let row = row?;
            all.get(&unique_key(entity_id, row, unique))
        };
        let unique = row.map(|row| row.unique_id.clone().unwrap_or_default());
        let before = row.and_then(|row| row.previous_unique_id.as_ref());
        all.contains_key(entity_id)
            || unique.is_some_and(|id| of(&id).is_some())
            || before.is_some_and(|id| of(id).is_some())
    }

    /// `get_or_allocate_aid_for_entity_id`.
    pub fn of(&mut self, entity_id: &str, row: Option<&Entity>) -> Option<u64> {
        let all = &mut self.kept.allocations;
        let unique = row.map(|row| {
            let unique = row.unique_id.clone().unwrap_or_default();
            let now = unique_key(entity_id, row, &unique);
            let before = row.previous_unique_id.as_ref().filter(|id| !id.is_null());
            if let Some(before) = before
                && !all.contains_key(&now)
                && let Some(aid) = all.remove(&unique_key(entity_id, row, before))
            {
                all.insert(now.clone(), aid);
                self.changed = true;
            }
            now
        });
        let known = unique.as_ref().and_then(|id| all.get(id));
        if let Some(aid) = known.or_else(|| all.get(entity_id)) {
            return Some(*aid);
        }
        let hashes = unique.as_deref().into_iter().chain([entity_id]).map(fnv1a);
        let randoms = (0..5).map(|_| rand::random_range(2..u64::MAX));
        let free = |aid: &u64| *aid > 1 && !self.used.contains(aid);
        let aid = hashes.chain(randoms).find(free)?;
        all.insert(unique.unwrap_or_else(|| entity_id.to_owned()), aid);
        self.used.insert(aid);
        self.changed = true;
        Some(aid)
    }
}

impl Iids {
    pub fn open(config: &Path, entry_id: &str) -> Result<Self, StoreError> {
        let store = iid_store(config, entry_id);
        let mut changed = false;
        // The version says what form it has.
        let kept = match store.load::<serde_json::Value>() {
            Ok(None) => Allocations::default(),
            Ok(Some(kept)) => serde_json::from_value(kept).map_err(|source| StoreError::Json {
                path: store.path().to_owned(),
                source,
            })?,
            // Before 2022.12 every part of every accessory had a number of
            // its own.
            Err(StoreError::TooOld { found: 1, .. }) => {
                let older = Store::new(config, format!("homekit.{entry_id}.iids"), 1, 1, false);
                let old: Allocations<BTreeMap<String, u64>> = older.load()?.unwrap_or_default();
                changed = true;
                Allocations {
                    allocations: migrate(old.allocations),
                }
            }
            Err(e) => return Err(e),
        };
        let last = kept.allocations.iter().filter_map(|(aid, parts)| {
            let last = parts.values().max().copied();
            Some((aid.parse().ok()?, last.unwrap_or(1)))
        });
        Ok(Self {
            last: last.collect(),
            kept,
            changed,
        })
    }
}

/// `IIDStorage._async_migrate_func`.
fn migrate(old: BTreeMap<String, u64>) -> Parts {
    let mut new = Parts::new();
    for (key, iid) in old {
        let Some((aid, rest)) = key.split_once('_') else {
            continue;
        };
        let parts = new.entry(aid.to_owned()).or_default();
        let mut split = rest.split('_');
        let information = split.next() == Some(INFORMATION) && split.nth(1) == Some("");
        if information {
            parts.insert(rest.to_owned(), 1);
        } else if iid != 1 {
            parts.insert(rest.to_owned(), iid);
        }
    }
    new
}

impl Numbers for Iids {
    /// `get_or_allocate_iid`.
    fn iid(&mut self, aid: u64, service: &str, unique: &str, characteristic: &str) -> u64 {
        let of = self.kept.allocations.entry(aid.to_string()).or_default();
        let last = self.last.entry(aid).or_insert(1);
        if service == INFORMATION && characteristic.is_empty() {
            return 1;
        }
        let key = format!("{service}_{unique}_{characteristic}_");
        *of.entry(key).or_insert_with(|| {
            *last += 1;
            self.changed = true;
            *last
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// What `_async_migrate_func` makes of the store from before 2022.12.
    #[test]
    fn the_older_numbers_are_kept() {
        let name = format!("hars-homekit-iids-{:x}", rand::random::<u64>());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(dir.join(".storage")).unwrap();
        let old = json!({"1_3E___": 1, "1_3E__14_": 2, "77_3E___": 9, "77_43___": 10,
                         "77_43__25_": 11, "77_49__25_": 1});
        let old = json!({"version": 1, "minor_version": 1, "key": "homekit.x.iids",
                         "data": {"allocations": old}});
        let file = dir.join(".storage/homekit.x.iids");
        std::fs::write(&file, old.to_string()).unwrap();
        let mut iids = Iids::open(&dir, "x").unwrap();
        assert!(iids.changed);
        assert_eq!(
            json!(iids.kept.allocations),
            json!({"1": {"3E___": 1, "3E__14_": 2},
                   "77": {"3E___": 1, "43___": 10, "43__25_": 11}})
        );
        assert_eq!(iids.iid(77, "43", "", "25"), 11);
        assert_eq!(iids.iid(77, "43", "", "8"), 12);
        // Written, it has the new form.
        iid_store(&dir, "x").save(&iids.kept).unwrap();
        let file: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(file["version"], 2);
        assert_eq!(
            json!(Iids::open(&dir, "x").unwrap().kept.allocations),
            json!(iids.kept.allocations)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

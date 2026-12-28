//! HA's entity descriptions for each Tuya category, read from
//! `descriptions.txt` (`scripts/vectors/tuya_descriptions.py` makes it from
//! HA 2026.6.1, and describes it). Everything found borrows the table.

const TABLE: &str = include_str!("descriptions.txt");

/// One entity description.
#[derive(Debug, Clone, Copy)]
pub(super) struct Row {
    /// The entity component: `switch`, `sensor`...
    pub platform: &'static str,
    /// The unique id's suffix after `tuya.<device id>`.
    pub key: &'static str,
    pub translation_key: Option<&'static str>,
    pub name: Option<Name>,
    fields: &'static str,
}

/// An entity's name in English.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Name {
    Text(&'static str),
    /// The translation key spelt out: `child_lock`, Child lock.
    Spelt(&'static str),
}

impl Name {
    pub fn text(self) -> String {
        match self {
            Name::Text(text) => text.to_owned(),
            Name::Spelt(key) => {
                let text = key.replace('_', " ");
                let mut chars = text.chars();
                let first = chars.next().map(|c| c.to_ascii_uppercase());
                first.into_iter().chain(chars).collect()
            }
        }
    }
}

impl Row {
    fn parse(platform: &'static str, line: &'static str) -> Self {
        let mut cells = line.splitn(4, '|');
        let mut cell = || cells.next().unwrap_or_default();
        let (key, translation, name) = (cell(), cell(), cell());
        let translation_key = match translation {
            "" => None,
            "=" => Some(key),
            other => Some(other),
        };
        Self {
            platform,
            key,
            translation_key,
            name: match name {
                "" => None,
                "=" => translation_key.map(Name::Spelt),
                text => Some(Name::Text(text)),
            },
            fields: cell(),
        }
    }

    /// The field of this letter.
    pub fn get(&self, letter: char) -> Option<&'static str> {
        self.fields
            .split('|')
            .find_map(|f| f.strip_prefix(letter)?.strip_prefix('='))
    }

    /// The data points a field names, in HA's order.
    pub fn codes(&self, letter: char) -> Vec<&'static str> {
        self.get(letter)
            .map(|c| c.split(',').collect())
            .unwrap_or_default()
    }

    pub fn has(&self, flag: &str) -> bool {
        self.fields.split('|').any(|f| f == flag)
    }

    /// The data points the entity is made for: the key, unless it says.
    pub fn dpcodes(&self) -> Vec<&'static str> {
        match self.get('d') {
            Some(codes) => codes.split(',').collect(),
            None => vec![self.key],
        }
    }

    pub fn device_class(&self) -> Option<&'static str> {
        self.get('c')
    }

    pub fn entity_category(&self) -> Option<&'static str> {
        Some(match self.get('e')? {
            "c" => "config",
            _ => "diagnostic",
        })
    }
}

/// The lines of the blocks whose header `wanted` takes: `[platform
/// categories]`.
fn blocks(
    mut wanted: impl FnMut(&'static str, &'static str) -> bool,
) -> impl Iterator<Item = (&'static str, &'static str)> {
    let mut platform = None;
    TABLE.lines().filter_map(move |line| {
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let (name, of) = header.split_once(' ').unwrap_or((header, ""));
            platform = wanted(name, of).then_some(name);
            return None;
        }
        Some((platform?, line))
    })
}

/// HA's descriptions for a category.
pub(super) fn rows(category: &str) -> impl Iterator<Item = Row> {
    blocks(move |platform, categories| {
        platform != "units" && categories.split(' ').any(|c| c == category)
    })
    .map(|(platform, line)| Row::parse(platform, line))
}

/// `DEVICE_CLASS_UNITS`: HA's spelling of a unit of this class, as Tuya
/// gives it or in lower case.
pub(super) fn unit(class: &str, given: &str) -> Option<&'static str> {
    let lower = given.to_lowercase();
    let find = |given: &str| {
        blocks(|platform, name| platform == "units" && name == class)
            .find(|(_, line)| line.split('|').any(|u| u == given))
            .map(|(_, line)| line.split('|').next().unwrap_or_default())
    };
    find(given).or_else(|| find(&lower))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_are_read() {
        let rows: Vec<Row> = rows("cs").collect();
        let lock = rows.iter().find(|r| r.key == "child_lock").unwrap();
        assert_eq!(
            (lock.platform, lock.translation_key),
            ("switch", Some("child_lock"))
        );
        assert_eq!(lock.name.unwrap().text(), "Child lock");
        assert_eq!(lock.entity_category(), Some("config"));
        assert_eq!(lock.get('i'), Some("mdi:account-lock"));
        let tank = rows.iter().find(|r| r.key == "fault_water_full").unwrap();
        assert_eq!(tank.dpcodes(), ["fault"]);
        assert_eq!(tank.get('b'), Some("water_full"));
        assert_eq!(tank.name, Some(Name::Text("Tank full")));
        let fan = rows.iter().find(|r| r.platform == "fan").unwrap();
        assert_eq!((fan.key, fan.name), ("", None));
        assert!(super::rows("unknown").next().is_none());
    }

    #[test]
    fn units_are_spelt_as_ha_does() {
        assert_eq!(unit("temperature", "℃"), Some("°C"));
        assert_eq!(unit("energy", "KWH"), Some("kWh"));
        assert_eq!(unit("ph", "ph"), Some(""));
        assert_eq!(unit("power", "V"), None);
    }
}

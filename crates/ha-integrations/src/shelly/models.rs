//! Shelly Gen2/Gen3/Gen4 model table and firmware version check, from
//! `aioshelly==13.26.1` (`aioshelly/const.py` and `aioshelly/common.py`).

/// Minimum firmware date (`YYYYMMDD`) fallback per RPC generation.
const GEN2_MIN_FW: u32 = 20230803;
const GEN3_MIN_FW: u32 = 20231102;
const GEN4_MIN_FW: u32 = 20240902;

/// `(model_id, human_name, min_fw_date, supported)` sorted by `model_id` for
/// binary search (all Gen2/Gen3/Gen4 models from `aioshelly==13.26.1`).
const MODELS: &[(&str, &str, u32, bool)] = &[
    (
        " SAWD-5A1XX10EU0",
        "Shelly Wall Display X2i",
        20230803,
        true,
    ),
    (
        "S3BL-C010007AEU",
        "Shelly Multicolor Bulb Gen3",
        20231102,
        true,
    ),
    ("S3BL-D010009AEU", "Shelly Duo Bulb Gen3", 20231102, true),
    (
        "S3DM-0010WW",
        "Shelly Dimmer 0/1-10V PM Gen3",
        20231102,
        true,
    ),
    ("S3DM-0A101WWL", "Shelly Dimmer Gen3", 20231102, true),
    ("S3DM-0A1WW", "Shelly DALI Dimmer Gen3", 20231102, true),
    ("S3EM-002CXCEU", "Shelly EM Gen3", 20231102, true),
    ("S3EM-003CXCEU63", "Shelly 3EM-63 Gen3", 20231102, true),
    ("S3GW-1DBT001", "Shelly BLU Gateway Gen3", 20250109, true),
    ("S3MX-0A", "Shelly X MOD1", 20231102, true),
    ("S3PL-00112EU", "Shelly Plug S Gen3", 20231102, true),
    ("S3PL-10112EU", "Shelly AZ Plug", 20231102, true),
    ("S3PL-20112EU", "Shelly Outdoor Plug S Gen3", 20231102, true),
    ("S3PL-30110EU", "Shelly Plug M Gen3", 20231102, true),
    ("S3PL-30116EU", "Shelly Plug PM Gen3", 20231102, true),
    ("S3PM-001PCEU16", "Shelly PM Mini Gen3", 20231102, true),
    ("S3SH-0A2P4EU", "Shelly Shutter", 20231102, true),
    ("S3SN-0024X", "Shelly I4 Gen3", 20231102, true),
    ("S3SN-0U12A", "Shelly H&T Gen3", 20231102, true),
    ("S3SN-0U53X", "Shelly Pill", 20240902, true),
    ("S3SN-1U12A", "Shelly AZ H&T", 20231102, false),
    ("S3SW-001P16EU", "Shelly 1PM Gen3", 20231102, true),
    ("S3SW-001P8EU", "Shelly 1PM Mini Gen3", 20231102, true),
    ("S3SW-001X16EU", "Shelly 1 Gen3", 20231102, true),
    ("S3SW-001X8EU", "Shelly 1 Mini Gen3", 20231102, true),
    ("S3SW-002P16EU", "Shelly 2PM Gen3", 20231102, true),
    ("S3SW-0A1X1EUL", "Shelly 1L Gen3", 20231102, true),
    ("S3SW-0A2X4EUL", "Shelly 2L Gen3", 20231102, true),
    ("S4DM-0A101WWL", "Shelly Dimmer Gen4", 20240902, true),
    ("S4EM-001PXCEU16", "Shelly EM Mini Gen4", 20240902, true),
    ("S4PB-00CU000002", "Shelly Cury", 20240902, true),
    ("S4PL-00116US", "Shelly Plug US Gen4", 20230803, true),
    (
        "S4PL-00415US",
        "Shelly Power Strip 4 US Gen4",
        20240902,
        true,
    ),
    ("S4PL-00416EU", "Shelly Power Strip 4 Gen4", 20240902, true),
    ("S4PL-10416EU", "Shelly Power Strip 4 Gen4", 20240902, true),
    ("S4SN-0071A", "Shelly Flood Gen4", 20240902, true),
    ("S4SN-0071Z", "Shelly Flood S Gen4", 20240902, true),
    ("S4SN-0A24X", "Shelly I4 Gen4", 20240902, true),
    ("S4SN-0U61X", "Shelly Presence Gen4", 20240902, true),
    ("S4SW-001P16EU", "Shelly 1PM Gen4", 20240902, true),
    ("S4SW-001P8EU", "Shelly 1PM Mini Gen4", 20240902, true),
    ("S4SW-001X16EU", "Shelly 1 Gen4", 20240902, true),
    ("S4SW-001X8EU", "Shelly 1 Mini Gen4", 20240902, true),
    ("S4SW-002P16EU", "Shelly 2PM Gen4", 20240902, true),
    ("S4SW-0A1X1EUL", "Shelly 1L Gen4", 20240902, true),
    ("S4SW-0A2X4EUL", "Shelly 2L Gen4", 20240902, true),
    ("SAWD-0A1XX10EU1", "Shelly Wall Display", 20250110, true),
    ("SAWD-2A1XX10EU1", "Shelly Wall Display X2", 20230803, true),
    ("SAWD-3A1XE10EU2", "Shelly Wall Display XL", 20230803, true),
    ("SNDC-0D4P10WW", "Shelly Plus RGBW PM", 20230803, true),
    ("SNDM-00100WW", "Shelly Plus 0-10V Dimmer", 20230803, true),
    ("SNDM-0013US", "Shelly Plus Wall Dimmer", 20230803, true),
    ("SNGW-0A11WW010", "Shelly Plus 10V", 20230803, true),
    ("SNGW-BT01", "Shelly BLU Gateway", 20230803, true),
    ("SNPL-00110IT", "Shelly Plus Plug IT", 20230803, true),
    ("SNPL-00112EU", "Shelly Plus Plug S", 20230803, true),
    ("SNPL-00112UK", "Shelly Plus Plug UK", 20230803, true),
    ("SNPL-00116US", "Shelly Plus Plug US", 20230803, true),
    ("SNPL-10112EU", "Shelly Plus Plug S", 20230803, true),
    ("SNPM-001PCEU16", "Shelly Plus PM Mini", 20230803, true),
    ("SNSN-0013A", "Shelly Plus H&T", 20230803, true),
    ("SNSN-0024X", "Shelly Plus I4", 20230803, true),
    ("SNSN-0031Z", "Shelly Plus Smoke", 20230803, true),
    ("SNSN-0043X", "Shelly Plus Uni", 20230803, true),
    ("SNSN-0D24X", "Shelly Plus I4DC", 20230803, true),
    ("SNSW-001P15UL", "Shelly Plus 1PM UL", 20230803, true),
    ("SNSW-001P16EU", "Shelly Plus 1PM", 20230803, true),
    ("SNSW-001P8EU", "Shelly Plus 1PM Mini", 20230803, true),
    ("SNSW-001X15UL", "Shelly Plus 1 UL", 20230803, true),
    ("SNSW-001X16EU", "Shelly Plus 1", 20230803, true),
    ("SNSW-001X8EU", "Shelly Plus 1 Mini", 20230803, true),
    ("SNSW-002P15UL", "Shelly Plus 2PM UL", 20230803, true),
    ("SNSW-002P16EU", "Shelly Plus 2PM", 20230803, true),
    ("SNSW-102P16EU", "Shelly Plus 2PM", 20230803, true),
    (
        "SPCC-001PE10EU",
        "Shelly Pro Dimmer 0/1-10V PM",
        20230803,
        true,
    ),
    ("SPDC-0D5PE16EU", "Shelly Pro RGBWW PM", 20230803, true),
    ("SPDM-001PE01EU", "Shelly Pro Dimmer 1PM", 20230803, true),
    ("SPDM-002PE01EU", "Shelly Pro Dimmer 2PM", 20230803, true),
    ("SPEM-002CEBEU50", "Shelly Pro EM", 20230803, true),
    ("SPEM-003CEBEU", "Shelly Pro 3EM", 20230803, true),
    ("SPEM-003CEBEU120", "Shelly Pro 3EM", 20230803, true),
    ("SPEM-003CEBEU400", "Shelly Pro 3EM-400", 20230803, true),
    ("SPEM-003CEBEU63", "Shelly Pro 3EM 3CT63", 20230803, true),
    ("SPSH-002PE16EU", "Shelly Pro Dual Cover PM", 20230803, true),
    ("SPSW-001PE16EU", "Shelly Pro 1PM", 20230803, true),
    ("SPSW-001XE16EU", "Shelly Pro 1", 20230803, true),
    ("SPSW-002PE16EU", "Shelly Pro 2PM", 20230803, true),
    ("SPSW-002XE16EU", "Shelly Pro 2", 20230803, true),
    ("SPSW-003XE16EU", "Shelly Pro 3", 20230803, true),
    ("SPSW-004PE16EU", "Shelly Pro 4PM", 20230803, true),
    ("SPSW-101PE16EU", "Shelly Pro 1PM", 20230803, true),
    ("SPSW-101XE16EU", "Shelly Pro 1", 20230803, true),
    ("SPSW-102XE16EU", "Shelly Pro 2", 20230803, true),
    ("SPSW-104PE16EU", "Shelly Pro 4PM", 20230803, true),
    ("SPSW-201PE15UL", "Shelly Pro 1PM UL", 20230803, true),
    ("SPSW-201PE16EU", "Shelly Pro 1PM", 20230803, true),
    ("SPSW-201XE15UL", "Shelly Pro 1 UL", 20230803, true),
    ("SPSW-201XE16EU", "Shelly Pro 1", 20230803, true),
    ("SPSW-202PE16EU", "Shelly Pro 2PM", 20230803, true),
    ("SPSW-202XE12UL", "Shelly Pro 2 UL", 20230803, true),
    ("SPSW-202XE16EU", "Shelly Pro 2", 20230803, true),
    ("SPSW-204PE16EU", "Shelly Pro 4PM", 20230803, true),
];

/// Human-readable model name from `aioshelly.const.MODEL_NAMES`, or `None` if
/// unknown.
pub fn model_name(model: &str) -> Option<&'static str> {
    MODELS
        .binary_search_by_key(&model, |&(id, _, _, _)| id)
        .ok()
        .map(|i| MODELS[i].1)
}

/// `aioshelly.common.is_firmware_supported` for RPC generations (Gen2–Gen4).
pub fn is_firmware_supported(generation: u64, model: &str, firmware_version: &str) -> bool {
    let min_date = match MODELS.binary_search_by_key(&model, |&(id, _, _, _)| id) {
        Ok(i) => {
            if !MODELS[i].3 {
                return false;
            }
            MODELS[i].2
        }
        Err(_) => match generation {
            2 => GEN2_MIN_FW,
            3 => GEN3_MIN_FW,
            4 => GEN4_MIN_FW,
            _ => return false,
        },
    };
    let Some(prefix) = firmware_version.get(..8) else {
        return false;
    };
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    prefix.parse::<u32>().is_ok_and(|date| date >= min_date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_checks_firmware() {
        for w in MODELS.windows(2) {
            assert!(w[0].0 < w[1].0, "unsorted: {} >= {}", w[0].0, w[1].0);
        }
        assert_eq!(model_name("SNSW-001P16EU"), Some("Shelly Plus 1PM"));
        assert_eq!(model_name("S3SW-001P16EU"), Some("Shelly 1PM Gen3"));
        assert!(is_firmware_supported(
            2,
            "SNSW-001P16EU",
            "20241011-114455/1.4.4-g6d2a586"
        ));
        assert!(!is_firmware_supported(
            2,
            "SNSW-001P16EU",
            "20230101-000000/0.14.0"
        ));
        assert!(!is_firmware_supported(
            3,
            "S3SN-1U12A",
            "20250101-000000/1.5.0"
        ));
    }
}

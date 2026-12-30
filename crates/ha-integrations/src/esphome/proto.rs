//! Hand-rolled minimal protobuf wire codec and message types for the
//! ESPHome Native API (`aioesphomeapi` 45.3.1 / `api.proto`).
//!
//! Covers the connection lifecycle (`Hello`, `Authentication`, `Ping`,
//! `Disconnect`, `GetTime`, `DeviceInfo`, `ListEntities`, `SubscribeStates`),
//! user-defined actions, the node's own Home Assistant actions, events and
//! state subscriptions, and the supported entity platforms (`sensor`, `text_sensor`,
//! `binary_sensor`, `switch`, `button`, `number`, `select`, `light`, `cover`,
//! `fan`, `lock`, `event`, `climate`).

use ha_core::py::str_json;
use serde_json::Value;
use std::fmt;

/// ESPHome API message type IDs (`MESSAGE_TYPE_TO_PROTO` in `aioesphomeapi`).
pub mod msg {
    pub const HELLO_REQUEST: u32 = 1;
    pub const HELLO_RESPONSE: u32 = 2;
    pub const AUTHENTICATION_REQUEST: u32 = 3;
    pub const AUTHENTICATION_RESPONSE: u32 = 4;
    pub const DISCONNECT_REQUEST: u32 = 5;
    pub const DISCONNECT_RESPONSE: u32 = 6;
    pub const PING_REQUEST: u32 = 7;
    pub const PING_RESPONSE: u32 = 8;
    pub const DEVICE_INFO_REQUEST: u32 = 9;
    pub const DEVICE_INFO_RESPONSE: u32 = 10;
    pub const LIST_ENTITIES_REQUEST: u32 = 11;
    pub const LIST_ENTITIES_BINARY_SENSOR_RESPONSE: u32 = 12;
    pub const LIST_ENTITIES_COVER_RESPONSE: u32 = 13;
    pub const LIST_ENTITIES_FAN_RESPONSE: u32 = 14;
    pub const LIST_ENTITIES_LIGHT_RESPONSE: u32 = 15;
    pub const LIST_ENTITIES_SENSOR_RESPONSE: u32 = 16;
    pub const LIST_ENTITIES_SWITCH_RESPONSE: u32 = 17;
    pub const LIST_ENTITIES_TEXT_SENSOR_RESPONSE: u32 = 18;
    pub const LIST_ENTITIES_DONE_RESPONSE: u32 = 19;
    pub const SUBSCRIBE_STATES_REQUEST: u32 = 20;
    pub const SUBSCRIBE_LOGS_REQUEST: u32 = 28;
    pub const SUBSCRIBE_LOGS_RESPONSE: u32 = 29;
    pub const BINARY_SENSOR_STATE_RESPONSE: u32 = 21;
    pub const COVER_STATE_RESPONSE: u32 = 22;
    pub const FAN_STATE_RESPONSE: u32 = 23;
    pub const LIGHT_STATE_RESPONSE: u32 = 24;
    pub const SENSOR_STATE_RESPONSE: u32 = 25;
    pub const SWITCH_STATE_RESPONSE: u32 = 26;
    pub const TEXT_SENSOR_STATE_RESPONSE: u32 = 27;
    pub const COVER_COMMAND_REQUEST: u32 = 30;
    pub const FAN_COMMAND_REQUEST: u32 = 31;
    pub const LIGHT_COMMAND_REQUEST: u32 = 32;
    pub const SWITCH_COMMAND_REQUEST: u32 = 33;
    pub const LIST_ENTITIES_CLIMATE_RESPONSE: u32 = 46;
    pub const CLIMATE_STATE_RESPONSE: u32 = 47;
    pub const CLIMATE_COMMAND_REQUEST: u32 = 48;
    pub const SUBSCRIBE_HOMEASSISTANT_SERVICES_REQUEST: u32 = 34;
    pub const HOMEASSISTANT_ACTION_REQUEST: u32 = 35;
    pub const SUBSCRIBE_HOME_ASSISTANT_STATES_REQUEST: u32 = 38;
    pub const SUBSCRIBE_HOME_ASSISTANT_STATE_RESPONSE: u32 = 39;
    pub const HOME_ASSISTANT_STATE_RESPONSE: u32 = 40;
    pub const LIST_ENTITIES_SERVICES_RESPONSE: u32 = 41;
    pub const EXECUTE_SERVICE_REQUEST: u32 = 42;
    pub const GET_TIME_REQUEST: u32 = 36;
    pub const GET_TIME_RESPONSE: u32 = 37;
    pub const LIST_ENTITIES_NUMBER_RESPONSE: u32 = 49;
    pub const NUMBER_STATE_RESPONSE: u32 = 50;
    pub const NUMBER_COMMAND_REQUEST: u32 = 51;
    pub const LIST_ENTITIES_SELECT_RESPONSE: u32 = 52;
    pub const SELECT_STATE_RESPONSE: u32 = 53;
    pub const SELECT_COMMAND_REQUEST: u32 = 54;
    pub const LIST_ENTITIES_LOCK_RESPONSE: u32 = 58;
    pub const LOCK_STATE_RESPONSE: u32 = 59;
    pub const LOCK_COMMAND_REQUEST: u32 = 60;
    pub const LIST_ENTITIES_BUTTON_RESPONSE: u32 = 61;
    pub const BUTTON_COMMAND_REQUEST: u32 = 62;
    pub const LIST_ENTITIES_MEDIA_PLAYER_RESPONSE: u32 = 63;
    pub const MEDIA_PLAYER_STATE_RESPONSE: u32 = 64;
    pub const MEDIA_PLAYER_COMMAND_REQUEST: u32 = 65;
    pub const SUBSCRIBE_BLUETOOTH_ADVERTISEMENTS: u32 = 66;
    pub const UNSUBSCRIBE_BLUETOOTH_ADVERTISEMENTS: u32 = 87;
    pub const BLUETOOTH_RAW_ADVERTISEMENTS: u32 = 93;
    pub const BLUETOOTH_SCANNER_STATE: u32 = 126;
    pub const BLUETOOTH_SCANNER_SET_MODE: u32 = 127;
    pub const LIST_ENTITIES_EVENT_RESPONSE: u32 = 107;
    pub const EVENT_RESPONSE: u32 = 108;
    pub const HOMEASSISTANT_ACTION_RESPONSE: u32 = 130;
    pub const EXECUTE_SERVICE_RESPONSE: u32 = 131;
}

/// Wire decode error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(&'static str);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for DecodeError {}

/// Protobuf wire encoder writing into a reusable byte buffer.
pub struct Encoder<'a> {
    buf: &'a mut Vec<u8>,
}

impl<'a> Encoder<'a> {
    pub fn new(buf: &'a mut Vec<u8>) -> Self {
        Self { buf }
    }

    pub fn write_varint(&mut self, mut v: u64) {
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                self.buf.push(byte | 0x80);
            } else {
                self.buf.push(byte);
                break;
            }
        }
    }

    fn tag(&mut self, field: u32, wire: u32) {
        self.write_varint(u64::from((field << 3) | wire));
    }

    pub fn bool_field(&mut self, field: u32, v: bool) {
        if v {
            self.tag(field, 0);
            self.buf.push(1);
        }
    }

    pub fn u32_field(&mut self, field: u32, v: u32) {
        if v != 0 {
            self.tag(field, 0);
            self.write_varint(u64::from(v));
        }
    }

    pub fn i32_field(&mut self, field: u32, v: i32) {
        if v != 0 {
            self.tag(field, 0);
            self.write_varint(v as i64 as u64);
        }
    }

    pub fn fixed32_field(&mut self, field: u32, v: u32) {
        if v != 0 {
            self.tag(field, 5);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
    }

    pub fn f32_field(&mut self, field: u32, v: f32) {
        if v != 0.0 || v.is_sign_negative() {
            self.tag(field, 5);
            self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
        }
    }

    pub fn str_field(&mut self, field: u32, s: &str) {
        if !s.is_empty() {
            self.item(field, s.as_bytes());
        }
    }

    /// One item of a repeated string or message field: written even when
    /// it is empty.
    pub fn item(&mut self, field: u32, bytes: &[u8]) {
        self.tag(field, 2);
        self.write_varint(bytes.len() as u64);
        self.buf.extend_from_slice(bytes);
    }
}

/// Protobuf wire decoder over a borrowed byte slice.
pub struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    pub fn read_varint(&mut self) -> Result<u64, DecodeError> {
        let mut res = 0u64;
        let mut shift = 0u32;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if shift >= 64 {
                return Err(DecodeError("varint overflow"));
            }
            if shift == 63 && b > 1 {
                return Err(DecodeError("varint overflow"));
            }
            res |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Ok(res);
            }
            shift += 7;
        }
        Err(DecodeError("truncated varint"))
    }

    pub fn next_tag(&mut self) -> Result<Option<(u32, u32)>, DecodeError> {
        if self.is_eof() {
            return Ok(None);
        }
        let tag = self.read_varint()?;
        let field = u32::try_from(tag >> 3).map_err(|_| DecodeError("field number overflow"))?;
        if field == 0 {
            return Err(DecodeError("zero field number"));
        }
        let wire = (tag & 7) as u32;
        Ok(Some((field, wire)))
    }

    pub fn read_fixed32(&mut self) -> Result<u32, DecodeError> {
        if self.pos + 4 > self.data.len() {
            return Err(DecodeError("truncated fixed32"));
        }
        let b: [u8; 4] = self.data[self.pos..self.pos + 4]
            .try_into()
            .expect("4 bytes");
        self.pos += 4;
        Ok(u32::from_le_bytes(b))
    }

    pub fn read_f32(&mut self) -> Result<f32, DecodeError> {
        Ok(f32::from_bits(self.read_fixed32()?))
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let len =
            usize::try_from(self.read_varint()?).map_err(|_| DecodeError("length overflow"))?;
        if self
            .pos
            .checked_add(len)
            .is_none_or(|e| e > self.data.len())
        {
            return Err(DecodeError("truncated length-delimited field"));
        }
        let slice = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    pub fn read_string(&mut self) -> Result<String, DecodeError> {
        let bytes = self.read_bytes()?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn read_bool(&mut self) -> Result<bool, DecodeError> {
        Ok(self.read_varint()? != 0)
    }

    pub fn read_u32(&mut self) -> Result<u32, DecodeError> {
        Ok(self.read_varint()? as u32)
    }

    pub fn read_i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.read_varint()? as i32)
    }

    pub fn skip(&mut self, wire: u32) -> Result<(), DecodeError> {
        match wire {
            0 => {
                self.read_varint()?;
                Ok(())
            }
            1 => {
                if self.pos + 8 > self.data.len() {
                    return Err(DecodeError("truncated fixed64"));
                }
                self.pos += 8;
                Ok(())
            }
            2 => {
                self.read_bytes()?;
                Ok(())
            }
            5 => {
                self.read_fixed32()?;
                Ok(())
            }
            _ => Err(DecodeError("unsupported wire type")),
        }
    }

    /// Read a packed or unpacked repeated varint (`u32`).
    pub fn read_packed_u32(&mut self, wire: u32, out: &mut Vec<u32>) -> Result<(), DecodeError> {
        match wire {
            0 => out.push(self.read_u32()?),
            2 => {
                let slice = self.read_bytes()?;
                let mut sub = Decoder::new(slice);
                while !sub.is_eof() {
                    out.push(sub.read_u32()?);
                }
            }
            _ => self.skip(wire)?,
        }
        Ok(())
    }
}

/// Encode a `u32` as a protobuf varuint into `out` (used by plaintext framing).
pub fn push_varuint(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            break;
        }
    }
}

// --------------------------------------------------------------- handshake & control

pub fn encode_hello_request(buf: &mut Vec<u8>, client_info: &str, major: u32, minor: u32) {
    buf.clear();
    let mut enc = Encoder::new(buf);
    enc.str_field(1, client_info);
    enc.u32_field(2, major);
    enc.u32_field(3, minor);
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelloResponse {
    pub api_version_major: u32,
    pub api_version_minor: u32,
    pub server_info: String,
    pub name: String,
}

impl HelloResponse {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 0) => out.api_version_major = d.read_u32()?,
                (2, 0) => out.api_version_minor = d.read_u32()?,
                (3, 2) => out.server_info = d.read_string()?,
                (4, 2) => out.name = d.read_string()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

pub fn encode_auth_request(buf: &mut Vec<u8>, password: &str) {
    buf.clear();
    let mut enc = Encoder::new(buf);
    enc.str_field(1, password);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuthenticationResponse {
    pub invalid_password: bool,
}

impl AuthenticationResponse {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 0) => out.invalid_password = d.read_bool()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

pub fn encode_get_time_response(buf: &mut Vec<u8>, epoch_seconds: u32, timezone: &str) {
    buf.clear();
    let mut enc = Encoder::new(buf);
    enc.fixed32_field(1, epoch_seconds);
    enc.str_field(2, timezone);
}

// --------------------------------------------------------------- device info

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AreaInfo {
    pub area_id: u32,
    pub name: String,
}

impl AreaInfo {
    fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 0) => out.area_id = d.read_u32()?,
                (2, 2) => out.name = d.read_string()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubDeviceInfo {
    pub device_id: u32,
    pub name: String,
    pub area_id: u32,
}

impl SubDeviceInfo {
    fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 0) => out.device_id = d.read_u32()?,
                (2, 2) => out.name = d.read_string()?,
                (3, 0) => out.area_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceInfoResponse {
    pub uses_password: bool,
    pub name: String,
    pub mac_address: String,
    pub esphome_version: String,
    pub compilation_time: String,
    pub model: String,
    pub has_deep_sleep: bool,
    pub project_name: String,
    pub project_version: String,
    pub webserver_port: u32,
    pub manufacturer: String,
    pub friendly_name: String,
    pub suggested_area: String,
    pub bluetooth_mac_address: String,
    pub legacy_bluetooth_proxy_version: u32,
    pub bluetooth_proxy_feature_flags: u32,
    pub api_encryption_supported: bool,
    pub devices: Vec<SubDeviceInfo>,
    pub areas: Vec<AreaInfo>,
    pub area: Option<AreaInfo>,
}

impl DeviceInfoResponse {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 0) => out.uses_password = d.read_bool()?,
                (2, 2) => out.name = d.read_string()?,
                (3, 2) => out.mac_address = d.read_string()?,
                (4, 2) => out.esphome_version = d.read_string()?,
                (5, 2) => out.compilation_time = d.read_string()?,
                (6, 2) => out.model = d.read_string()?,
                (7, 0) => out.has_deep_sleep = d.read_bool()?,
                (8, 2) => out.project_name = d.read_string()?,
                (9, 2) => out.project_version = d.read_string()?,
                (10, 0) => out.webserver_port = d.read_u32()?,
                (11, 0) => out.legacy_bluetooth_proxy_version = d.read_u32()?,
                (12, 2) => out.manufacturer = d.read_string()?,
                (13, 2) => out.friendly_name = d.read_string()?,
                (15, 0) => out.bluetooth_proxy_feature_flags = d.read_u32()?,
                (16, 2) => out.suggested_area = d.read_string()?,
                (18, 2) => out.bluetooth_mac_address = d.read_string()?,
                (19, 0) => out.api_encryption_supported = d.read_bool()?,
                (20, 2) => out.devices.push(SubDeviceInfo::decode(d.read_bytes()?)?),
                (21, 2) => out.areas.push(AreaInfo::decode(d.read_bytes()?)?),
                (22, 2) => out.area = Some(AreaInfo::decode(d.read_bytes()?)?),
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

// --------------------------------------------------------------- entity static info

/// `EntityCategory` enum in `api.proto`.
pub fn entity_category_str(raw: u32) -> Option<&'static str> {
    match raw {
        1 => Some("config"),
        2 => Some("diagnostic"),
        _ => None,
    }
}

/// `SensorStateClass` enum in `api.proto` + `legacy_last_reset_type == AUTO (2)`.
pub fn sensor_state_class_str(state_class: u32, legacy_last_reset: u32) -> Option<&'static str> {
    if state_class == 1 && legacy_last_reset == 2 {
        return Some("total_increasing");
    }
    match state_class {
        1 => Some("measurement"),
        2 => Some("total_increasing"),
        3 => Some("total"),
        4 => Some("measurement_angle"),
        _ => None,
    }
}

/// `NumberMode` enum in `api.proto`.
pub fn number_mode_str(raw: u32) -> &'static str {
    match raw {
        1 => "box",
        2 => "slider",
        _ => "auto",
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SensorInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub unit_of_measurement: String,
    pub accuracy_decimals: i32,
    pub force_update: bool,
    pub device_class: String,
    pub state_class: u32,
    pub legacy_last_reset_type: u32,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub device_id: u32,
}

impl SensorInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 2) => out.unit_of_measurement = d.read_string()?,
                (7, 0) => out.accuracy_decimals = d.read_i32()?,
                (8, 0) => out.force_update = d.read_bool()?,
                (9, 2) => out.device_class = d.read_string()?,
                (10, 0) => out.state_class = d.read_u32()?,
                (11, 0) => out.legacy_last_reset_type = d.read_u32()?,
                (12, 0) => out.disabled_by_default = d.read_bool()?,
                (13, 0) => out.entity_category = d.read_u32()?,
                (14, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextSensorInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub device_class: String,
    pub device_id: u32,
}

impl TextSensorInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 0) => out.disabled_by_default = d.read_bool()?,
                (7, 0) => out.entity_category = d.read_u32()?,
                (8, 2) => out.device_class = d.read_string()?,
                (9, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BinarySensorInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub device_class: String,
    pub is_status_binary_sensor: bool,
    pub disabled_by_default: bool,
    pub icon: String,
    pub entity_category: u32,
    pub device_id: u32,
}

impl BinarySensorInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.device_class = d.read_string()?,
                (6, 0) => out.is_status_binary_sensor = d.read_bool()?,
                (7, 0) => out.disabled_by_default = d.read_bool()?,
                (8, 2) => out.icon = d.read_string()?,
                (9, 0) => out.entity_category = d.read_u32()?,
                (10, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitchInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub assumed_state: bool,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub device_class: String,
    pub device_id: u32,
}

impl SwitchInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 0) => out.assumed_state = d.read_bool()?,
                (7, 0) => out.disabled_by_default = d.read_bool()?,
                (8, 0) => out.entity_category = d.read_u32()?,
                (9, 2) => out.device_class = d.read_string()?,
                (10, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ButtonInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub device_class: String,
    pub device_id: u32,
}

impl ButtonInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 0) => out.disabled_by_default = d.read_bool()?,
                (7, 0) => out.entity_category = d.read_u32()?,
                (8, 2) => out.device_class = d.read_string()?,
                (9, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub device_class: String,
    pub event_types: Vec<String>,
    pub device_id: u32,
}

impl EventInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 0) => out.disabled_by_default = d.read_bool()?,
                (7, 0) => out.entity_category = d.read_u32()?,
                (8, 2) => out.device_class = d.read_string()?,
                (9, 2) => out.event_types.push(d.read_string()?),
                (10, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NumberInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub min_value: f32,
    pub max_value: f32,
    pub step: f32,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub unit_of_measurement: String,
    pub mode: u32,
    pub device_class: String,
    pub device_id: u32,
}

impl NumberInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 5) => out.min_value = d.read_f32()?,
                (7, 5) => out.max_value = d.read_f32()?,
                (8, 5) => out.step = d.read_f32()?,
                (9, 0) => out.disabled_by_default = d.read_bool()?,
                (10, 0) => out.entity_category = d.read_u32()?,
                (11, 2) => out.unit_of_measurement = d.read_string()?,
                (12, 0) => out.mode = d.read_u32()?,
                (13, 2) => out.device_class = d.read_string()?,
                (14, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub options: Vec<String>,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub device_id: u32,
}

impl SelectInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 2) => out.options.push(d.read_string()?),
                (7, 0) => out.disabled_by_default = d.read_bool()?,
                (8, 0) => out.entity_category = d.read_u32()?,
                (9, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LightInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub supported_color_modes: Vec<u32>,
    pub legacy_supports_brightness: bool,
    pub legacy_supports_rgb: bool,
    pub legacy_supports_white_value: bool,
    pub legacy_supports_color_temperature: bool,
    pub min_mireds: f32,
    pub max_mireds: f32,
    pub effects: Vec<String>,
    pub disabled_by_default: bool,
    pub icon: String,
    pub entity_category: u32,
    pub device_id: u32,
}

impl LightInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 0) => out.legacy_supports_brightness = d.read_bool()?,
                (6, 0) => out.legacy_supports_rgb = d.read_bool()?,
                (7, 0) => out.legacy_supports_white_value = d.read_bool()?,
                (8, 0) => out.legacy_supports_color_temperature = d.read_bool()?,
                (9, 5) => out.min_mireds = d.read_f32()?,
                (10, 5) => out.max_mireds = d.read_f32()?,
                (11, 2) => out.effects.push(d.read_string()?),
                (12, w) => d.read_packed_u32(w, &mut out.supported_color_modes)?,
                (13, 0) => out.disabled_by_default = d.read_bool()?,
                (14, 2) => out.icon = d.read_string()?,
                (15, 0) => out.entity_category = d.read_u32()?,
                (16, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }

    /// `LightInfo.supported_color_modes_compat` for `api_version`.
    pub fn supported_color_modes_compat(&self, major: u32, minor: u32) -> Vec<u32> {
        if (major, minor) < (1, 6) {
            let mode = match (
                self.legacy_supports_brightness,
                self.legacy_supports_rgb,
                self.legacy_supports_white_value,
                self.legacy_supports_color_temperature,
            ) {
                (false, false, false, false) => Some(1),
                (true, false, false, false) => Some(1 | 2),
                (true, false, false, true) => Some(1 | 2 | 8),
                (true, true, false, false) => Some(1 | 2 | 32),
                (true, true, true, false) => Some(1 | 2 | 32 | 4),
                (true, true, false, true) => Some(1 | 2 | 32 | 8),
                (true, true, true, true) => Some(1 | 2 | 32 | 4 | 8),
                _ => None,
            };
            return mode.into_iter().collect();
        }
        self.supported_color_modes.clone()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub assumed_state: bool,
    pub supports_position: bool,
    pub supports_tilt: bool,
    pub device_class: String,
    pub disabled_by_default: bool,
    pub icon: String,
    pub entity_category: u32,
    pub supports_stop: bool,
    pub device_id: u32,
}

impl CoverInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 0) => out.assumed_state = d.read_bool()?,
                (6, 0) => out.supports_position = d.read_bool()?,
                (7, 0) => out.supports_tilt = d.read_bool()?,
                (8, 2) => out.device_class = d.read_string()?,
                (9, 0) => out.disabled_by_default = d.read_bool()?,
                (10, 2) => out.icon = d.read_string()?,
                (11, 0) => out.entity_category = d.read_u32()?,
                (12, 0) => out.supports_stop = d.read_bool()?,
                (13, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FanInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub supports_oscillation: bool,
    pub supports_speed: bool,
    pub supports_direction: bool,
    pub supported_speed_count: i32,
    pub disabled_by_default: bool,
    pub icon: String,
    pub entity_category: u32,
    pub supported_preset_modes: Vec<String>,
    pub device_id: u32,
}

impl FanInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 0) => out.supports_oscillation = d.read_bool()?,
                (6, 0) => out.supports_speed = d.read_bool()?,
                (7, 0) => out.supports_direction = d.read_bool()?,
                (8, 0) => out.supported_speed_count = d.read_i32()?,
                (9, 0) => out.disabled_by_default = d.read_bool()?,
                (10, 2) => out.icon = d.read_string()?,
                (11, 0) => out.entity_category = d.read_u32()?,
                (12, 2) => out.supported_preset_modes.push(d.read_string()?),
                (13, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub assumed_state: bool,
    pub supports_open: bool,
    pub requires_code: bool,
    pub code_format: String,
    pub device_id: u32,
}

impl LockInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 0) => out.disabled_by_default = d.read_bool()?,
                (7, 0) => out.entity_category = d.read_u32()?,
                (8, 0) => out.assumed_state = d.read_bool()?,
                (9, 0) => out.supports_open = d.read_bool()?,
                (10, 0) => out.requires_code = d.read_bool()?,
                (11, 2) => out.code_format = d.read_string()?,
                (12, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

/// `ListEntitiesClimateResponse`. The mode lists are the wire's enum values;
/// ones `aioesphomeapi` doesn't know are left to the platform to drop.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClimateInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub supports_current_temperature: bool,
    pub supports_two_point_target_temperature: bool,
    pub supported_modes: Vec<u32>,
    pub visual_min_temperature: f32,
    pub visual_max_temperature: f32,
    pub visual_target_temperature_step: f32,
    pub legacy_supports_away: bool,
    pub supports_action: bool,
    pub supported_fan_modes: Vec<u32>,
    pub supported_swing_modes: Vec<u32>,
    pub supported_custom_fan_modes: Vec<String>,
    pub supported_presets: Vec<u32>,
    pub supported_custom_presets: Vec<String>,
    pub disabled_by_default: bool,
    pub icon: String,
    pub entity_category: u32,
    pub visual_current_temperature_step: f32,
    pub supports_current_humidity: bool,
    pub supports_target_humidity: bool,
    pub visual_min_humidity: f32,
    pub visual_max_humidity: f32,
    pub device_id: u32,
    pub feature_flags: u32,
}

impl ClimateInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 0) => out.supports_current_temperature = d.read_bool()?,
                (6, 0) => out.supports_two_point_target_temperature = d.read_bool()?,
                (7, 0 | 2) => d.read_packed_u32(w, &mut out.supported_modes)?,
                (8, 5) => out.visual_min_temperature = d.read_f32()?,
                (9, 5) => out.visual_max_temperature = d.read_f32()?,
                (10, 5) => out.visual_target_temperature_step = d.read_f32()?,
                (11, 0) => out.legacy_supports_away = d.read_bool()?,
                (12, 0) => out.supports_action = d.read_bool()?,
                (13, 0 | 2) => d.read_packed_u32(w, &mut out.supported_fan_modes)?,
                (14, 0 | 2) => d.read_packed_u32(w, &mut out.supported_swing_modes)?,
                (15, 2) => out.supported_custom_fan_modes.push(d.read_string()?),
                (16, 0 | 2) => d.read_packed_u32(w, &mut out.supported_presets)?,
                (17, 2) => out.supported_custom_presets.push(d.read_string()?),
                (18, 0) => out.disabled_by_default = d.read_bool()?,
                (19, 2) => out.icon = d.read_string()?,
                (20, 0) => out.entity_category = d.read_u32()?,
                (21, 5) => out.visual_current_temperature_step = d.read_f32()?,
                (22, 0) => out.supports_current_humidity = d.read_bool()?,
                (23, 0) => out.supports_target_humidity = d.read_bool()?,
                (24, 5) => out.visual_min_humidity = d.read_f32()?,
                (25, 5) => out.visual_max_humidity = d.read_f32()?,
                (26, 0) => out.device_id = d.read_u32()?,
                (27, 0) => out.feature_flags = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

/// `ListEntitiesMediaPlayerResponse`, but for the formats to convert media
/// to, which hars doesn't.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaPlayerInfo {
    pub object_id: String,
    pub key: u32,
    pub name: String,
    pub icon: String,
    pub disabled_by_default: bool,
    pub entity_category: u32,
    pub supports_pause: bool,
    pub device_id: u32,
    pub feature_flags: u32,
}

impl MediaPlayerInfo {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.object_id = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => out.name = d.read_string()?,
                (5, 2) => out.icon = d.read_string()?,
                (6, 0) => out.disabled_by_default = d.read_bool()?,
                (7, 0) => out.entity_category = d.read_u32()?,
                (8, 0) => out.supports_pause = d.read_bool()?,
                (10, 0) => out.device_id = d.read_u32()?,
                (11, 0) => out.feature_flags = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EntityInfo {
    Sensor(SensorInfo),
    TextSensor(TextSensorInfo),
    BinarySensor(BinarySensorInfo),
    Switch(SwitchInfo),
    Button(ButtonInfo),
    Event(EventInfo),
    Number(NumberInfo),
    Select(SelectInfo),
    Light(LightInfo),
    Cover(CoverInfo),
    Fan(FanInfo),
    Lock(LockInfo),
    // Boxed: far larger than the others, and most nodes have none.
    Climate(Box<ClimateInfo>),
    MediaPlayer(MediaPlayerInfo),
}

impl EntityInfo {
    /// Decode one `ListEntities*Response`, returning `Ok(None)` for entity
    /// platforms `hars` does not run yet.
    pub fn decode(msg_type: u32, data: &[u8]) -> Result<Option<Self>, DecodeError> {
        Ok(match msg_type {
            msg::LIST_ENTITIES_SENSOR_RESPONSE => Some(Self::Sensor(SensorInfo::decode(data)?)),
            msg::LIST_ENTITIES_TEXT_SENSOR_RESPONSE => {
                Some(Self::TextSensor(TextSensorInfo::decode(data)?))
            }
            msg::LIST_ENTITIES_BINARY_SENSOR_RESPONSE => {
                Some(Self::BinarySensor(BinarySensorInfo::decode(data)?))
            }
            msg::LIST_ENTITIES_SWITCH_RESPONSE => Some(Self::Switch(SwitchInfo::decode(data)?)),
            msg::LIST_ENTITIES_BUTTON_RESPONSE => Some(Self::Button(ButtonInfo::decode(data)?)),
            msg::LIST_ENTITIES_EVENT_RESPONSE => Some(Self::Event(EventInfo::decode(data)?)),
            msg::LIST_ENTITIES_NUMBER_RESPONSE => Some(Self::Number(NumberInfo::decode(data)?)),
            msg::LIST_ENTITIES_SELECT_RESPONSE => Some(Self::Select(SelectInfo::decode(data)?)),
            msg::LIST_ENTITIES_LIGHT_RESPONSE => Some(Self::Light(LightInfo::decode(data)?)),
            msg::LIST_ENTITIES_COVER_RESPONSE => Some(Self::Cover(CoverInfo::decode(data)?)),
            msg::LIST_ENTITIES_FAN_RESPONSE => Some(Self::Fan(FanInfo::decode(data)?)),
            msg::LIST_ENTITIES_LOCK_RESPONSE => Some(Self::Lock(LockInfo::decode(data)?)),
            msg::LIST_ENTITIES_CLIMATE_RESPONSE => {
                Some(Self::Climate(Box::new(ClimateInfo::decode(data)?)))
            }
            msg::LIST_ENTITIES_MEDIA_PLAYER_RESPONSE => {
                Some(Self::MediaPlayer(MediaPlayerInfo::decode(data)?))
            }
            _ => None,
        })
    }

    pub fn device_id(&self) -> u32 {
        match self {
            Self::Sensor(i) => i.device_id,
            Self::TextSensor(i) => i.device_id,
            Self::BinarySensor(i) => i.device_id,
            Self::Switch(i) => i.device_id,
            Self::Button(i) => i.device_id,
            Self::Event(i) => i.device_id,
            Self::Number(i) => i.device_id,
            Self::Select(i) => i.device_id,
            Self::Light(i) => i.device_id,
            Self::Cover(i) => i.device_id,
            Self::Fan(i) => i.device_id,
            Self::Lock(i) => i.device_id,
            Self::Climate(i) => i.device_id,
            Self::MediaPlayer(i) => i.device_id,
        }
    }

    pub fn key(&self) -> u32 {
        match self {
            Self::Sensor(i) => i.key,
            Self::TextSensor(i) => i.key,
            Self::BinarySensor(i) => i.key,
            Self::Switch(i) => i.key,
            Self::Button(i) => i.key,
            Self::Event(i) => i.key,
            Self::Number(i) => i.key,
            Self::Select(i) => i.key,
            Self::Light(i) => i.key,
            Self::Cover(i) => i.key,
            Self::Fan(i) => i.key,
            Self::Lock(i) => i.key,
            Self::Climate(i) => i.key,
            Self::MediaPlayer(i) => i.key,
        }
    }

    pub fn object_id(&self) -> &str {
        match self {
            Self::Sensor(i) => &i.object_id,
            Self::TextSensor(i) => &i.object_id,
            Self::BinarySensor(i) => &i.object_id,
            Self::Switch(i) => &i.object_id,
            Self::Button(i) => &i.object_id,
            Self::Event(i) => &i.object_id,
            Self::Number(i) => &i.object_id,
            Self::Select(i) => &i.object_id,
            Self::Light(i) => &i.object_id,
            Self::Cover(i) => &i.object_id,
            Self::Fan(i) => &i.object_id,
            Self::Lock(i) => &i.object_id,
            Self::Climate(i) => &i.object_id,
            Self::MediaPlayer(i) => &i.object_id,
        }
    }

    /// HA entity domain (`sensor`, `binary_sensor`, ...).
    pub fn ha_domain(&self) -> &'static str {
        match self {
            Self::Sensor(_) | Self::TextSensor(_) => "sensor",
            Self::BinarySensor(_) => "binary_sensor",
            Self::Switch(_) => "switch",
            Self::Button(_) => "button",
            Self::Event(_) => "event",
            Self::Number(_) => "number",
            Self::Select(_) => "select",
            Self::Light(_) => "light",
            Self::Cover(_) => "cover",
            Self::Fan(_) => "fan",
            Self::Lock(_) => "lock",
            Self::Climate(_) => "climate",
            Self::MediaPlayer(_) => "media_player",
        }
    }

    /// `_TYPE_TO_NAME` in `aioesphomeapi/model.py` (used in `build_unique_id`).
    pub fn unique_type_name(&self) -> &'static str {
        match self {
            Self::Sensor(_) => "sensor",
            Self::TextSensor(_) => "text_sensor",
            Self::BinarySensor(_) => "binary_sensor",
            Self::Switch(_) => "switch",
            Self::Button(_) => "button",
            Self::Event(_) => "event",
            Self::Number(_) => "number",
            Self::Select(_) => "select",
            Self::Light(_) => "light",
            Self::Cover(_) => "cover",
            Self::Fan(_) => "fan",
            Self::Lock(_) => "lock",
            Self::Climate(_) => "climate",
            Self::MediaPlayer(_) => "media_player",
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Sensor(i) => &i.name,
            Self::TextSensor(i) => &i.name,
            Self::BinarySensor(i) => &i.name,
            Self::Switch(i) => &i.name,
            Self::Button(i) => &i.name,
            Self::Event(i) => &i.name,
            Self::Number(i) => &i.name,
            Self::Select(i) => &i.name,
            Self::Light(i) => &i.name,
            Self::Cover(i) => &i.name,
            Self::Fan(i) => &i.name,
            Self::Lock(i) => &i.name,
            Self::Climate(i) => &i.name,
            Self::MediaPlayer(i) => &i.name,
        }
    }

    pub fn icon(&self) -> &str {
        match self {
            Self::Sensor(i) => &i.icon,
            Self::TextSensor(i) => &i.icon,
            Self::BinarySensor(i) => &i.icon,
            Self::Switch(i) => &i.icon,
            Self::Button(i) => &i.icon,
            Self::Event(i) => &i.icon,
            Self::Number(i) => &i.icon,
            Self::Select(i) => &i.icon,
            Self::Light(i) => &i.icon,
            Self::Cover(i) => &i.icon,
            Self::Fan(i) => &i.icon,
            Self::Lock(i) => &i.icon,
            Self::Climate(i) => &i.icon,
            Self::MediaPlayer(i) => &i.icon,
        }
    }

    pub fn disabled_by_default(&self) -> bool {
        match self {
            Self::Sensor(i) => i.disabled_by_default,
            Self::TextSensor(i) => i.disabled_by_default,
            Self::BinarySensor(i) => i.disabled_by_default,
            Self::Switch(i) => i.disabled_by_default,
            Self::Button(i) => i.disabled_by_default,
            Self::Event(i) => i.disabled_by_default,
            Self::Number(i) => i.disabled_by_default,
            Self::Select(i) => i.disabled_by_default,
            Self::Light(i) => i.disabled_by_default,
            Self::Cover(i) => i.disabled_by_default,
            Self::Fan(i) => i.disabled_by_default,
            Self::Lock(i) => i.disabled_by_default,
            Self::Climate(i) => i.disabled_by_default,
            Self::MediaPlayer(i) => i.disabled_by_default,
        }
    }

    pub fn entity_category(&self) -> u32 {
        match self {
            Self::Sensor(i) => i.entity_category,
            Self::TextSensor(i) => i.entity_category,
            Self::BinarySensor(i) => i.entity_category,
            Self::Switch(i) => i.entity_category,
            Self::Button(i) => i.entity_category,
            Self::Event(i) => i.entity_category,
            Self::Number(i) => i.entity_category,
            Self::Select(i) => i.entity_category,
            Self::Light(i) => i.entity_category,
            Self::Cover(i) => i.entity_category,
            Self::Fan(i) => i.entity_category,
            Self::Lock(i) => i.entity_category,
            Self::Climate(i) => i.entity_category,
            Self::MediaPlayer(i) => i.entity_category,
        }
    }
}

// --------------------------------------------------------------- entity states

/// `ClimateStateResponse`; the modes are the wire's enum values.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClimateState {
    pub key: u32,
    pub mode: u32,
    pub current_temperature: f32,
    pub target_temperature: f32,
    pub target_temperature_low: f32,
    pub target_temperature_high: f32,
    pub unused_legacy_away: bool,
    pub action: u32,
    pub fan_mode: u32,
    pub swing_mode: u32,
    pub custom_fan_mode: String,
    pub preset: u32,
    pub custom_preset: String,
    pub current_humidity: f32,
    pub target_humidity: f32,
    pub device_id: u32,
}

impl ClimateState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.mode = d.read_u32()?,
                (3, 5) => out.current_temperature = d.read_f32()?,
                (4, 5) => out.target_temperature = d.read_f32()?,
                (5, 5) => out.target_temperature_low = d.read_f32()?,
                (6, 5) => out.target_temperature_high = d.read_f32()?,
                (7, 0) => out.unused_legacy_away = d.read_bool()?,
                (8, 0) => out.action = d.read_u32()?,
                (9, 0) => out.fan_mode = d.read_u32()?,
                (10, 0) => out.swing_mode = d.read_u32()?,
                (11, 2) => out.custom_fan_mode = d.read_string()?,
                (12, 0) => out.preset = d.read_u32()?,
                (13, 2) => out.custom_preset = d.read_string()?,
                (14, 5) => out.current_humidity = d.read_f32()?,
                (15, 5) => out.target_humidity = d.read_f32()?,
                (16, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SensorState {
    pub key: u32,
    pub state: f32,
    pub missing_state: bool,
    pub device_id: u32,
}

impl SensorState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 5) => out.state = d.read_f32()?,
                (3, 0) => out.missing_state = d.read_bool()?,
                (4, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextSensorState {
    pub key: u32,
    pub state: String,
    pub missing_state: bool,
    pub device_id: u32,
}

impl TextSensorState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 2) => out.state = d.read_string()?,
                (3, 0) => out.missing_state = d.read_bool()?,
                (4, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BinarySensorState {
    pub key: u32,
    pub state: bool,
    pub missing_state: bool,
    pub device_id: u32,
}

impl BinarySensorState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.state = d.read_bool()?,
                (3, 0) => out.missing_state = d.read_bool()?,
                (4, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwitchState {
    pub key: u32,
    pub state: bool,
    pub device_id: u32,
}

impl SwitchState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.state = d.read_bool()?,
                (3, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NumberState {
    pub key: u32,
    pub state: f32,
    pub missing_state: bool,
    pub device_id: u32,
}

impl NumberState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 5) => out.state = d.read_f32()?,
                (3, 0) => out.missing_state = d.read_bool()?,
                (4, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectState {
    pub key: u32,
    pub state: String,
    pub missing_state: bool,
    pub device_id: u32,
}

impl SelectState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 2) => out.state = d.read_string()?,
                (3, 0) => out.missing_state = d.read_bool()?,
                (4, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LightState {
    pub key: u32,
    pub state: bool,
    pub brightness: f32,
    pub color_mode: u32,
    pub color_brightness: f32,
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub white: f32,
    pub color_temperature: f32,
    pub cold_white: f32,
    pub warm_white: f32,
    pub effect: String,
    pub device_id: u32,
}

impl LightState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.state = d.read_bool()?,
                (3, 5) => out.brightness = d.read_f32()?,
                (4, 5) => out.red = d.read_f32()?,
                (5, 5) => out.green = d.read_f32()?,
                (6, 5) => out.blue = d.read_f32()?,
                (7, 5) => out.white = d.read_f32()?,
                (8, 5) => out.color_temperature = d.read_f32()?,
                (9, 2) => out.effect = d.read_string()?,
                (10, 5) => out.color_brightness = d.read_f32()?,
                (11, 0) => out.color_mode = d.read_u32()?,
                (12, 5) => out.cold_white = d.read_f32()?,
                (13, 5) => out.warm_white = d.read_f32()?,
                (14, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CoverState {
    pub key: u32,
    pub legacy_state: u32,
    pub position: f32,
    pub tilt: f32,
    pub current_operation: u32,
    pub device_id: u32,
}

impl CoverState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.legacy_state = d.read_u32()?,
                (3, 5) => out.position = d.read_f32()?,
                (4, 5) => out.tilt = d.read_f32()?,
                (5, 0) => out.current_operation = d.read_u32()?,
                (6, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FanState {
    pub key: u32,
    pub state: bool,
    pub oscillating: bool,
    pub speed: u32,
    pub direction: u32,
    pub speed_level: i32,
    pub preset_mode: String,
    pub device_id: u32,
}

impl FanState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.state = d.read_bool()?,
                (3, 0) => out.oscillating = d.read_bool()?,
                (4, 0) => out.speed = d.read_u32()?,
                (5, 0) => out.direction = d.read_u32()?,
                (6, 0) => out.speed_level = d.read_i32()?,
                (7, 2) => out.preset_mode = d.read_string()?,
                (8, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LockState {
    pub key: u32,
    pub state: u32,
    pub device_id: u32,
}

impl LockState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.state = d.read_u32()?,
                (3, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventState {
    pub key: u32,
    pub event_type: String,
    pub device_id: u32,
}

impl EventState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 2) => out.event_type = d.read_string()?,
                (3, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

/// `MediaPlayerStateResponse`; the state is the wire's enum value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaPlayerState {
    pub key: u32,
    pub state: u32,
    pub volume: f32,
    pub muted: bool,
    pub device_id: u32,
}

impl MediaPlayerState {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 5) => out.key = d.read_fixed32()?,
                (2, 0) => out.state = d.read_u32()?,
                (3, 5) => out.volume = d.read_f32()?,
                (4, 0) => out.muted = d.read_bool()?,
                (5, 0) => out.device_id = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EntityState {
    Sensor(SensorState),
    TextSensor(TextSensorState),
    BinarySensor(BinarySensorState),
    Switch(SwitchState),
    Number(NumberState),
    Select(SelectState),
    Light(LightState),
    Cover(CoverState),
    Fan(FanState),
    Lock(LockState),
    Climate(Box<ClimateState>),
    MediaPlayer(MediaPlayerState),
    Event(EventState),
}

impl EntityState {
    pub fn decode(msg_type: u32, data: &[u8]) -> Result<Option<Self>, DecodeError> {
        Ok(match msg_type {
            msg::SENSOR_STATE_RESPONSE => Some(Self::Sensor(SensorState::decode(data)?)),
            msg::TEXT_SENSOR_STATE_RESPONSE => {
                Some(Self::TextSensor(TextSensorState::decode(data)?))
            }
            msg::BINARY_SENSOR_STATE_RESPONSE => {
                Some(Self::BinarySensor(BinarySensorState::decode(data)?))
            }
            msg::SWITCH_STATE_RESPONSE => Some(Self::Switch(SwitchState::decode(data)?)),
            msg::NUMBER_STATE_RESPONSE => Some(Self::Number(NumberState::decode(data)?)),
            msg::SELECT_STATE_RESPONSE => Some(Self::Select(SelectState::decode(data)?)),
            msg::LIGHT_STATE_RESPONSE => Some(Self::Light(LightState::decode(data)?)),
            msg::COVER_STATE_RESPONSE => Some(Self::Cover(CoverState::decode(data)?)),
            msg::FAN_STATE_RESPONSE => Some(Self::Fan(FanState::decode(data)?)),
            msg::LOCK_STATE_RESPONSE => Some(Self::Lock(LockState::decode(data)?)),
            msg::CLIMATE_STATE_RESPONSE => {
                Some(Self::Climate(Box::new(ClimateState::decode(data)?)))
            }
            msg::MEDIA_PLAYER_STATE_RESPONSE => {
                Some(Self::MediaPlayer(MediaPlayerState::decode(data)?))
            }
            msg::EVENT_RESPONSE => Some(Self::Event(EventState::decode(data)?)),
            _ => None,
        })
    }
}

// --------------------------------------------------------------- actions

/// `UserServiceArgType` in `api.proto`.
pub mod arg {
    pub const BOOL: u32 = 0;
    pub const INT: u32 = 1;
    pub const FLOAT: u32 = 2;
    pub const STRING: u32 = 3;
    pub const BOOL_ARRAY: u32 = 4;
    pub const INT_ARRAY: u32 = 5;
    pub const FLOAT_ARRAY: u32 = 6;
    pub const STRING_ARRAY: u32 = 7;
}

/// `ListEntitiesServicesResponse`: an action the node's YAML defines
/// (`api: actions:`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserService {
    pub name: String,
    pub key: u32,
    /// Names and types ([`arg`]).
    pub args: Vec<(String, u32)>,
    /// `SupportsResponseType`.
    pub supports_response: u32,
}

/// A message of a string and a string or an enum: a map entry, or an
/// action's argument.
fn decode_pair(data: &[u8]) -> Result<(String, String, u32), DecodeError> {
    let mut d = Decoder::new(data);
    let mut out = (String::new(), String::new(), 0);
    while let Some((f, w)) = d.next_tag()? {
        match (f, w) {
            (1, 2) => out.0 = d.read_string()?,
            (2, 2) => out.1 = d.read_string()?,
            (2, 0) => out.2 = d.read_u32()?,
            _ => d.skip(w)?,
        }
    }
    Ok(out)
}

impl UserService {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.name = d.read_string()?,
                (2, 5) => out.key = d.read_fixed32()?,
                (3, 2) => {
                    let (name, _, kind) = decode_pair(d.read_bytes()?)?;
                    out.args.push((name, kind));
                }
                (4, 0) => out.supports_response = d.read_u32()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }

    /// `ExecuteServiceRequest` with `data`, which the action's schema has
    /// coerced. `call_id` is 0 when no answer is expected; a node before
    /// API 1.3 reads integers from their old field. `Err` is an integer
    /// that doesn't fit.
    pub fn encode_call(
        &self,
        data: &serde_json::Map<String, Value>,
        call_id: u32,
        return_response: bool,
        legacy_int: bool,
    ) -> Result<Vec<u8>, String> {
        let int = |v: &Value| {
            v.as_i64()
                .and_then(|i| i32::try_from(i).ok())
                .ok_or_else(|| format!("Value out of range: {}", str_json(v)))
        };
        let zigzag = |i: i32| ((i << 1) ^ (i >> 31)) as u32;
        let float = |v: &Value| v.as_f64().unwrap_or_default() as f32;
        let mut buf = Vec::with_capacity(32);
        let mut req = Encoder::new(&mut buf);
        req.fixed32_field(1, self.key);
        let mut one = Vec::new();
        for (name, kind) in &self.args {
            one.clear();
            let mut e = Encoder::new(&mut one);
            let v = data.get(name).unwrap_or(&Value::Null);
            match *kind {
                arg::BOOL => e.bool_field(1, v.as_bool() == Some(true)),
                arg::INT if legacy_int => e.i32_field(2, int(v)?),
                arg::INT => e.u32_field(5, zigzag(int(v)?)),
                arg::FLOAT => e.f32_field(3, float(v)),
                arg::STRING => e.str_field(4, v.as_str().unwrap_or_default()),
                // Arrays aren't packed, and keep items that are defaults.
                _ => {
                    for v in v.as_array().into_iter().flatten() {
                        match *kind {
                            arg::BOOL_ARRAY => {
                                e.tag(6, 0);
                                e.write_varint(u64::from(v.as_bool() == Some(true)));
                            }
                            arg::INT_ARRAY => {
                                e.tag(7, 0);
                                e.write_varint(u64::from(zigzag(int(v)?)));
                            }
                            arg::FLOAT_ARRAY => {
                                e.tag(8, 5);
                                e.buf.extend_from_slice(&float(v).to_le_bytes());
                            }
                            _ => e.item(9, v.as_str().unwrap_or_default().as_bytes()),
                        }
                    }
                }
            }
            req.item(2, &one);
        }
        req.u32_field(3, call_id);
        req.bool_field(4, return_response);
        Ok(buf)
    }
}

/// `ExecuteServiceResponse`, and `HomeassistantActionResponse`, which is
/// the same the other way round.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionResponse {
    pub call_id: u32,
    pub success: bool,
    pub error_message: String,
    /// JSON.
    pub response_data: Vec<u8>,
}

impl ActionResponse {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 0) => out.call_id = d.read_u32()?,
                (2, 0) => out.success = d.read_bool()?,
                (3, 2) => out.error_message = d.read_string()?,
                (4, 2) => out.response_data = d.read_bytes()?.to_vec(),
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut e = Encoder::new(&mut buf);
        e.u32_field(1, self.call_id);
        e.bool_field(2, self.success);
        e.str_field(3, &self.error_message);
        if !self.response_data.is_empty() {
            e.item(4, &self.response_data);
        }
        buf
    }
}

/// `HomeassistantActionRequest`: a node's `homeassistant.action`,
/// `homeassistant.event` or `homeassistant.tag_scanned`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionRequest {
    pub service: String,
    pub data: Vec<(String, String)>,
    pub data_template: Vec<(String, String)>,
    pub variables: Vec<(String, String)>,
    pub is_event: bool,
    /// 0: the node doesn't want to know how it went.
    pub call_id: u32,
    pub wants_response: bool,
    pub response_template: String,
}

impl ActionRequest {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.service = d.read_string()?,
                (2..=4, 2) => {
                    let (key, value, _) = decode_pair(d.read_bytes()?)?;
                    let map = match f {
                        2 => &mut out.data,
                        3 => &mut out.data_template,
                        _ => &mut out.variables,
                    };
                    map.push((key, value));
                }
                (5, 0) => out.is_event = d.read_bool()?,
                (6, 0) => out.call_id = d.read_u32()?,
                (7, 0) => out.wants_response = d.read_bool()?,
                (8, 2) => out.response_template = d.read_string()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

/// `SubscribeHomeAssistantStateResponse`: a state (or attribute) of Home
/// Assistant the node wants, now or from now on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateRequest {
    pub entity_id: String,
    pub attribute: String,
    pub once: bool,
}

impl StateRequest {
    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut d = Decoder::new(data);
        let mut out = Self::default();
        while let Some((f, w)) = d.next_tag()? {
            match (f, w) {
                (1, 2) => out.entity_id = d.read_string()?,
                (2, 2) => out.attribute = d.read_string()?,
                (3, 0) => out.once = d.read_bool()?,
                _ => d.skip(w)?,
            }
        }
        Ok(out)
    }
}

/// `HomeAssistantStateResponse`.
pub fn encode_home_assistant_state(entity_id: &str, state: &str, attribute: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut e = Encoder::new(&mut buf);
    e.str_field(1, entity_id);
    e.str_field(2, state);
    e.str_field(3, attribute);
    buf
}

// --------------------------------------------------------------- commands

pub fn encode_switch_command(buf: &mut Vec<u8>, key: u32, state: bool, device_id: u32) {
    buf.clear();
    let mut enc = Encoder::new(buf);
    enc.fixed32_field(1, key);
    enc.bool_field(2, state);
    enc.u32_field(3, device_id);
}

pub fn encode_button_command(buf: &mut Vec<u8>, key: u32, device_id: u32) {
    buf.clear();
    let mut enc = Encoder::new(buf);
    enc.fixed32_field(1, key);
    enc.u32_field(2, device_id);
}

pub fn encode_number_command(buf: &mut Vec<u8>, key: u32, state: f32, device_id: u32) {
    buf.clear();
    let mut enc = Encoder::new(buf);
    enc.fixed32_field(1, key);
    enc.f32_field(2, state);
    enc.u32_field(3, device_id);
}

pub fn encode_select_command(buf: &mut Vec<u8>, key: u32, state: &str, device_id: u32) {
    buf.clear();
    let mut enc = Encoder::new(buf);
    enc.fixed32_field(1, key);
    enc.str_field(2, state);
    enc.u32_field(3, device_id);
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LightCommand {
    pub key: u32,
    pub device_id: u32,
    pub state: Option<bool>,
    pub brightness: Option<f32>,
    pub color_mode: Option<u32>,
    pub color_brightness: Option<f32>,
    pub rgb: Option<[f32; 3]>,
    pub white: Option<f32>,
    pub color_temperature: Option<f32>,
    pub cold_white: Option<f32>,
    pub warm_white: Option<f32>,
    pub transition_length_ms: Option<u32>,
    pub flash_length_ms: Option<u32>,
    pub effect: Option<String>,
}

impl LightCommand {
    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.clear();
        let mut enc = Encoder::new(buf);
        enc.fixed32_field(1, self.key);
        if let Some(state) = self.state {
            enc.bool_field(2, true);
            enc.bool_field(3, state);
        }
        if let Some(brightness) = self.brightness {
            enc.bool_field(4, true);
            enc.f32_field(5, brightness);
        }
        if let Some([r, g, b]) = self.rgb {
            enc.bool_field(6, true);
            enc.f32_field(7, r);
            enc.f32_field(8, g);
            enc.f32_field(9, b);
        }
        if let Some(white) = self.white {
            enc.bool_field(10, true);
            enc.f32_field(11, white);
        }
        if let Some(ct) = self.color_temperature {
            enc.bool_field(12, true);
            enc.f32_field(13, ct);
        }
        if let Some(t) = self.transition_length_ms {
            enc.bool_field(14, true);
            enc.u32_field(15, t);
        }
        if let Some(fl) = self.flash_length_ms {
            enc.bool_field(16, true);
            enc.u32_field(17, fl);
        }
        if let Some(effect) = &self.effect {
            enc.bool_field(18, true);
            enc.str_field(19, effect);
        }
        if let Some(cb) = self.color_brightness {
            enc.bool_field(20, true);
            enc.f32_field(21, cb);
        }
        if let Some(cm) = self.color_mode {
            enc.bool_field(22, true);
            enc.u32_field(23, cm);
        }
        if let Some(cw) = self.cold_white {
            enc.bool_field(24, true);
            enc.f32_field(25, cw);
        }
        if let Some(ww) = self.warm_white {
            enc.bool_field(26, true);
            enc.f32_field(27, ww);
        }
        enc.u32_field(28, self.device_id);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CoverCommand {
    pub key: u32,
    pub device_id: u32,
    pub legacy_command: Option<u32>,
    pub position: Option<f32>,
    pub tilt: Option<f32>,
    pub stop: bool,
}

impl CoverCommand {
    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.clear();
        let mut enc = Encoder::new(buf);
        enc.fixed32_field(1, self.key);
        if let Some(legacy) = self.legacy_command {
            enc.bool_field(2, true);
            enc.u32_field(3, legacy);
        }
        if let Some(position) = self.position {
            enc.bool_field(4, true);
            enc.f32_field(5, position);
        }
        if let Some(tilt) = self.tilt {
            enc.bool_field(6, true);
            enc.f32_field(7, tilt);
        }
        enc.bool_field(8, self.stop);
        enc.u32_field(9, self.device_id);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FanCommand {
    pub key: u32,
    pub device_id: u32,
    pub state: Option<bool>,
    pub speed: Option<u32>,
    pub oscillating: Option<bool>,
    pub direction: Option<u32>,
    pub speed_level: Option<i32>,
    pub preset_mode: Option<String>,
}

impl FanCommand {
    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.clear();
        let mut enc = Encoder::new(buf);
        enc.fixed32_field(1, self.key);
        if let Some(state) = self.state {
            enc.bool_field(2, true);
            enc.bool_field(3, state);
        }
        if let Some(speed) = self.speed {
            enc.bool_field(4, true);
            enc.u32_field(5, speed);
        }
        if let Some(oscillating) = self.oscillating {
            enc.bool_field(6, true);
            enc.bool_field(7, oscillating);
        }
        if let Some(direction) = self.direction {
            enc.bool_field(8, true);
            enc.u32_field(9, direction);
        }
        if let Some(speed_level) = self.speed_level {
            enc.bool_field(10, true);
            enc.i32_field(11, speed_level);
        }
        if let Some(preset_mode) = &self.preset_mode {
            enc.bool_field(12, true);
            enc.str_field(13, preset_mode);
        }
        enc.u32_field(14, self.device_id);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockCommand {
    pub key: u32,
    pub command: u32,
    pub code: Option<String>,
    pub device_id: u32,
}

impl LockCommand {
    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.clear();
        let mut enc = Encoder::new(buf);
        enc.fixed32_field(1, self.key);
        enc.u32_field(2, self.command);
        if let Some(code) = &self.code {
            enc.str_field(4, code);
        }
        enc.u32_field(5, self.device_id);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaPlayerCommand {
    pub key: u32,
    pub command: Option<u32>,
    pub volume: Option<f32>,
    pub media_url: Option<String>,
    pub announcement: Option<bool>,
    pub device_id: u32,
}

impl MediaPlayerCommand {
    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.clear();
        let mut enc = Encoder::new(buf);
        enc.fixed32_field(1, self.key);
        if let Some(command) = self.command {
            enc.bool_field(2, true);
            enc.u32_field(3, command);
        }
        if let Some(volume) = self.volume {
            enc.bool_field(4, true);
            enc.f32_field(5, volume);
        }
        if let Some(media_url) = &self.media_url {
            enc.bool_field(6, true);
            enc.str_field(7, media_url);
        }
        if let Some(announcement) = self.announcement {
            enc.bool_field(8, true);
            enc.bool_field(9, announcement);
        }
        enc.u32_field(10, self.device_id);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClimateCommand {
    pub key: u32,
    pub device_id: u32,
    pub mode: Option<u32>,
    pub target_temperature: Option<f32>,
    pub target_temperature_low: Option<f32>,
    pub target_temperature_high: Option<f32>,
    /// `preset` on an API older than 1.5: away or home.
    pub legacy_away: Option<bool>,
    pub fan_mode: Option<u32>,
    pub swing_mode: Option<u32>,
    pub custom_fan_mode: Option<String>,
    pub preset: Option<u32>,
    pub custom_preset: Option<String>,
    pub target_humidity: Option<f32>,
}

impl ClimateCommand {
    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.clear();
        let mut enc = Encoder::new(buf);
        enc.fixed32_field(1, self.key);
        if let Some(mode) = self.mode {
            enc.bool_field(2, true);
            enc.u32_field(3, mode);
        }
        if let Some(t) = self.target_temperature {
            enc.bool_field(4, true);
            enc.f32_field(5, t);
        }
        if let Some(t) = self.target_temperature_low {
            enc.bool_field(6, true);
            enc.f32_field(7, t);
        }
        if let Some(t) = self.target_temperature_high {
            enc.bool_field(8, true);
            enc.f32_field(9, t);
        }
        if let Some(away) = self.legacy_away {
            enc.bool_field(10, true);
            enc.bool_field(11, away);
        }
        if let Some(fan) = self.fan_mode {
            enc.bool_field(12, true);
            enc.u32_field(13, fan);
        }
        if let Some(swing) = self.swing_mode {
            enc.bool_field(14, true);
            enc.u32_field(15, swing);
        }
        if let Some(fan) = &self.custom_fan_mode {
            enc.bool_field(16, true);
            enc.str_field(17, fan);
        }
        if let Some(preset) = self.preset {
            enc.bool_field(18, true);
            enc.u32_field(19, preset);
        }
        if let Some(preset) = &self.custom_preset {
            enc.bool_field(20, true);
            enc.str_field(21, preset);
        }
        if let Some(humidity) = self.target_humidity {
            enc.bool_field(22, true);
            enc.f32_field(23, humidity);
        }
        enc.u32_field(24, self.device_id);
    }
}

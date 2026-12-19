//! Single command and state topics from HA's components/mqtt/{lock,cover,fan}.py.
//! Unlike switches these platforms aren't RestoreEntity. Their current state
//! comes from broker reports or an optimistic command after publication.

use crate::{cover, fan, lock};
use serde_json::{Map, Value, json};

#[derive(Debug)]
pub enum Actuator {
    Lock {
        code_format: Option<String>,
        lock: String,
        unlock: String,
        open: Option<String>,
        reset: String,
        states: [String; 7],
    },
    Cover {
        device_class: Option<String>,
        open: Option<String>,
        close: Option<String>,
        stop: Option<String>,
        states: [String; 5],
    },
    Fan {
        on: String,
        off: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Operation {
    Lock,
    Unlock,
    Release,
    Open,
    Close,
    Stop,
    Power(bool),
}

/// HA keeps is_locked separately from the higher-priority status flags.
/// In particular, an optimistic lock command doesn't clear a jam or open latch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    Lock {
        status: Option<&'static str>,
        locked: Option<bool>,
    },
    Cover {
        state: &'static str,
        last_open: bool,
    },
    Fan(Option<bool>),
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Lock {
                status: Some(s), ..
            } => s,
            Self::Lock {
                locked: Some(true), ..
            } => "locked",
            Self::Lock {
                locked: Some(false),
                ..
            } => "unlocked",
            Self::Cover { state, .. } => state,
            Self::Fan(Some(true)) => "on",
            Self::Fan(Some(false)) => "off",
            _ => "unknown",
        }
    }

    pub fn closed(self) -> Option<bool> {
        (self.name() != "unknown").then(|| self.name() == "closed")
    }

    pub fn assume(&mut self, op: Operation) -> bool {
        match (self, op) {
            (Self::Lock { locked, .. }, Operation::Lock | Operation::Unlock) => {
                *locked = Some(op == Operation::Lock);
            }
            (Self::Lock { status, .. }, Operation::Release) => {
                if !matches!(*status, Some("jammed" | "opening" | "locking")) {
                    *status = Some("open");
                }
            }
            (Self::Cover { state, .. }, Operation::Open) => *state = "open",
            (Self::Cover { state, .. }, Operation::Close) => *state = "closed",
            (Self::Fan(on), Operation::Power(to)) => *on = Some(to),
            _ => return false, // stop has no assumed state
        }
        true
    }
}

impl Actuator {
    pub fn initial(&self, optimistic: bool) -> State {
        match self {
            Self::Lock { .. } => State::Lock {
                status: None,
                locked: optimistic.then_some(false),
            },
            Self::Cover { .. } => State::Cover {
                state: "unknown",
                last_open: true,
            },
            Self::Fan { .. } => State::Fan(None),
        }
    }

    pub fn features(&self) -> u32 {
        match self {
            Self::Lock { open: Some(_), .. } => lock::feature::OPEN,
            Self::Lock { .. } => 0,
            Self::Cover {
                open, close, stop, ..
            } => {
                let mut flags = 0;
                if open.is_some() {
                    flags |= cover::feature::OPEN;
                }
                if close.is_some() {
                    flags |= cover::feature::CLOSE;
                }
                if stop.is_some() {
                    flags |= cover::feature::STOP;
                }
                flags
            }
            Self::Fan { .. } => fan::feature::TURN_ON | fan::feature::TURN_OFF,
        }
    }

    pub fn payload(&self, op: Operation) -> Option<&str> {
        match (self, op) {
            (Self::Lock { lock, .. }, Operation::Lock) => Some(lock),
            (Self::Lock { unlock, .. }, Operation::Unlock) => Some(unlock),
            (Self::Lock { open, .. }, Operation::Release)
            | (Self::Cover { open, .. }, Operation::Open) => open.as_deref(),
            (Self::Cover { close, .. }, Operation::Close) => close.as_deref(),
            (Self::Cover { stop, .. }, Operation::Stop) => stop.as_deref(),
            (Self::Fan { on, .. }, Operation::Power(true)) => Some(on),
            (Self::Fan { off, .. }, Operation::Power(false)) => Some(off),
            _ => None,
        }
    }

    pub fn attributes(&self, state: State, attrs: &mut Map<String, Value>) {
        match self {
            Self::Lock {
                code_format: Some(code),
                ..
            } => {
                attrs.insert("code_format".into(), json!(code));
            }
            Self::Cover { .. } => {
                attrs.insert("is_closed".into(), json!(state.closed()));
            }
            _ => {}
        }
    }

    pub fn report(&self, current: &mut State, value: &str) -> bool {
        if value.is_empty() {
            return false;
        }
        let old = *current;
        match (self, &mut *current) {
            (Self::Lock { reset, states, .. }, State::Lock { status, locked }) => {
                if value.trim().is_empty() {
                    return false;
                }
                if value == reset {
                    *status = None;
                    *locked = None;
                } else if let Some(i) = states.iter().position(|s| s == value) {
                    // LockEntity.state checks these flags in priority order.
                    *status = ["jammed", "opening", "locking", "open", "unlocking"]
                        .get(i)
                        .copied();
                    *locked = Some(i == 5);
                }
            }
            (Self::Cover { states, .. }, State::Cover { state, last_open }) => {
                let [stopped, opening, closing, open, closed] = states;
                let before = *state;
                *state = if value == stopped {
                    if matches!(before, "closed" | "closing") {
                        "closed"
                    } else {
                        "open"
                    }
                } else if value == opening {
                    *last_open = true;
                    "opening"
                } else if value == closing {
                    *last_open = false;
                    "closing"
                } else if value == open {
                    "open"
                } else if value == closed {
                    "closed"
                } else if value == "None" {
                    "unknown"
                } else {
                    tracing::warn!(
                        "Payload is not supported (e.g. open, closed, opening, closing, stopped): {value}"
                    );
                    return false;
                };
            }
            (Self::Fan { on, off }, State::Fan(power)) => {
                *power = if value == on {
                    Some(true)
                } else if value == off {
                    Some(false)
                } else if value == "None" {
                    None
                } else {
                    return false;
                };
            }
            _ => return false,
        }
        *current != old
    }
}

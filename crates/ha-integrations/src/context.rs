//! The context of an entity's last service call (`helpers/entity.py`).

/// Entity._async_write_ha_state discards expired contexts on the next
/// write. A subsequent wall-clock correction cannot revive one.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Recent(Option<Box<(jiff::Timestamp, ha_core::Context)>>);

impl Recent {
    pub fn new(clock: &ha_core::Clock, context: ha_core::Context) -> Self {
        Self(Some(Box::new((clock.now(), context))))
    }

    pub fn get(&mut self, clock: &ha_core::Clock) -> Option<ha_core::Context> {
        let (set, context) = self.0.as_deref()?;
        if clock.now().as_microsecond() - set.as_microsecond() > 5_000_000 {
            self.0 = None;
            return None;
        }
        Some(context.clone())
    }
}

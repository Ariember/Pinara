use serde::{Deserialize, Serialize};

/// Restore geometry in logical pixels. Minimized and fullscreen states are not persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowPlacement {
    pub position: [i32; 2],
    pub size: [u32; 2],
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_uuid: Option<String>,
}

impl WindowPlacement {
    pub fn is_valid(&self) -> bool {
        self.position
            .iter()
            .all(|value| value.unsigned_abs() <= 1_000_000)
            && self.size.iter().all(|value| (1..=32_768).contains(value))
            && self.display_uuid.as_ref().is_none_or(|uuid| {
                uuid.len() == 36
                    && uuid.bytes().enumerate().all(|(index, byte)| {
                        if matches!(index, 8 | 13 | 18 | 23) {
                            byte == b'-'
                        } else {
                            byte.is_ascii_hexdigit()
                        }
                    })
            })
    }
}

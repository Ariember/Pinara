use crate::ProjectSerialConfig;

/// Windows COM alias and the PnP identity observed during enumeration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SerialPortInfo {
    pub port_name: String,
    pub device_id: String,
    pub friendly_name: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SerialParity {
    None,
    Odd,
    Even,
    Mark,
    Space,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SerialConfig {
    pub baud_rate: u32,
    pub data_bits: u8,
    pub parity: SerialParity,
    pub stop_bits: u8,
}

impl SerialConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.baud_rate == 0 {
            return Err(crate::tr!("core.misc.serial_baud_rate_zero"));
        }
        if !(5..=8).contains(&self.data_bits) {
            return Err(crate::tr!("core.misc.serial_data_bits_range"));
        }
        if !matches!(self.stop_bits, 1 | 2) || (self.data_bits == 5 && self.stop_bits == 2) {
            return Err(crate::tr!("core.misc.serial_stop_bits_invalid"));
        }
        Ok(())
    }
}

impl TryFrom<&ProjectSerialConfig> for SerialConfig {
    type Error = &'static str;

    fn try_from(project: &ProjectSerialConfig) -> Result<Self, Self::Error> {
        let config = Self {
            baud_rate: project.baud_rate,
            data_bits: project.data_bits,
            stop_bits: project.stop_bits,
            parity: match project.parity.to_ascii_lowercase().as_str() {
                "none" => SerialParity::None,
                "odd" => SerialParity::Odd,
                "even" => SerialParity::Even,
                "mark" => SerialParity::Mark,
                "space" => SerialParity::Space,
                _ => return Err(crate::tr!("core.misc.serial_unknown_parity")),
            },
        };
        config.validate()?;
        Ok(config)
    }
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self::try_from(&ProjectSerialConfig::default()).expect("valid project serial defaults")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_line_settings_survive_conversion() {
        assert_eq!(
            SerialConfig::default(),
            SerialConfig {
                baud_rate: 115_200,
                data_bits: 8,
                parity: SerialParity::None,
                stop_bits: 1,
            }
        );
        let mut project = ProjectSerialConfig {
            baud_rate: 9600,
            data_bits: 7,
            parity: "EvEn".into(),
            stop_bits: 2,
        };
        assert_eq!(
            SerialConfig::try_from(&project).unwrap(),
            SerialConfig {
                baud_rate: 9600,
                data_bits: 7,
                parity: SerialParity::Even,
                stop_bits: 2,
            }
        );
        project.parity = "invalid".into();
        assert!(SerialConfig::try_from(&project).is_err());
    }

    #[test]
    fn rejects_unsupported_line_formats_before_open() {
        let config = SerialConfig::default();
        for invalid in [
            SerialConfig {
                baud_rate: 0,
                ..config
            },
            SerialConfig {
                data_bits: 9,
                ..config
            },
            SerialConfig {
                stop_bits: 3,
                ..config
            },
            SerialConfig {
                data_bits: 5,
                stop_bits: 2,
                ..config
            },
        ] {
            assert!(invalid.validate().is_err());
        }
    }
}

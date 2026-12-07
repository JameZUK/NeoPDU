//! Which PSoC drives which outlet, per model (`device.model` in the unit's config).
//!
//! From the stock topology files `rpc_10x2.top` and `rpc_8x1.top`.

/// A relay-board controller: its RS-485 address and how many outlets it drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controller {
    /// Bus address.
    pub addr: u8,
    /// Outlets on this controller (local indexes `0..outlets`).
    pub outlets: u8,
}

/// Supported models.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// `10x2`: DPXR20A-16. 20 outlets on four PSoCs of 5.
    Px10x2,
    /// `8x1`: DPCR8A-16. 8 outlets on PSoCs of 5 and 3.
    Px8x1,
}

const C10X2: [Controller; 4] = [
    Controller {
        addr: 0x20,
        outlets: 5,
    },
    Controller {
        addr: 0x21,
        outlets: 5,
    },
    Controller {
        addr: 0x22,
        outlets: 5,
    },
    Controller {
        addr: 0x23,
        outlets: 5,
    },
];
const C8X1: [Controller; 2] = [
    Controller {
        addr: 0x20,
        outlets: 5,
    },
    Controller {
        addr: 0x21,
        outlets: 3,
    },
];

impl Model {
    /// Parse the stock config's `device.model` value.
    pub fn from_config(model: &str) -> Option<Self> {
        match model {
            "10x2" => Some(Model::Px10x2),
            "8x1" => Some(Model::Px8x1),
            _ => None,
        }
    }

    /// Controllers in outlet order.
    pub fn controllers(self) -> &'static [Controller] {
        match self {
            Model::Px10x2 => &C10X2,
            Model::Px8x1 => &C8X1,
        }
    }

    /// Total outlets.
    pub fn outlets(self) -> u8 {
        self.controllers().iter().map(|c| c.outlets).sum()
    }

    /// Map a 1-based outlet number (as on the label) to `(address, local index)`.
    pub fn locate(self, outlet: u8) -> Option<(u8, u8)> {
        let mut first = 1u8;
        for c in self.controllers() {
            if outlet >= first && outlet < first + c.outlets {
                return Some((c.addr, outlet - first));
            }
            first += c.outlets;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn px10x2_mapping() {
        let m = Model::from_config("10x2").unwrap();
        assert_eq!(m.outlets(), 20);
        assert_eq!(m.locate(1), Some((0x20, 0)));
        assert_eq!(m.locate(5), Some((0x20, 4)));
        assert_eq!(m.locate(6), Some((0x21, 0)));
        assert_eq!(m.locate(11), Some((0x22, 0)));
        assert_eq!(m.locate(20), Some((0x23, 4)));
        assert_eq!(m.locate(0), None);
        assert_eq!(m.locate(21), None);
    }

    #[test]
    fn px8x1_mapping() {
        let m = Model::from_config("8x1").unwrap();
        assert_eq!(m.outlets(), 8);
        assert_eq!(m.locate(5), Some((0x20, 4)));
        assert_eq!(m.locate(6), Some((0x21, 0)));
        assert_eq!(m.locate(8), Some((0x21, 2)));
        assert_eq!(m.locate(9), None);
        assert!(Model::from_config("4x5").is_none());
    }
}

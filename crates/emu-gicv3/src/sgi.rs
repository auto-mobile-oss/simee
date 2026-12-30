//! Software generated interrupts (IHI 0069, `ICC_SGI1R_EL1`).

/// What a write of an SGI register sends.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Sgi {
    /// 0 to 15.
    pub intid: u32,
    /// The group the target must have the INTID in: `ICC_SGI1R_EL1` sends group 1.
    pub group1: bool,
    /// Every vCPU but the sender; the four fields below don't count.
    pub others: bool,
    /// `Aff3.Aff2.Aff1.0`.
    pub cluster: u32,
    /// Which 16 values of affinity 0 `list` names.
    pub range: u32,
    pub list: u32,
}

impl Sgi {
    /// The SGI that writing `value` sends.
    pub fn decode(value: u64, group1: bool) -> Sgi {
        let aff1 = ((value >> 16) & 0xff) as u32;
        let aff2 = ((value >> 32) & 0xff) as u32;
        let aff3 = ((value >> 48) & 0xff) as u32;
        Sgi {
            intid: ((value >> 24) & 0xf) as u32,
            group1,
            others: value & (1u64 << 40) != 0,
            cluster: aff3 << 24 | aff2 << 16 | aff1 << 8,
            range: ((value >> 44) & 0xf) as u32,
            list: (value & 0xffff) as u32,
        }
    }

    /// Whether it goes to the vCPU with this affinity; `sender` says that vCPU wrote it.
    pub fn targets(&self, affinity: u32, sender: bool) -> bool {
        if self.others {
            return !sender;
        }
        let aff0 = affinity & 0xff;
        affinity & 0xffff_ff00 == self.cluster && aff0 / 16 == self.range && self.list & (1u32 << (aff0 % 16)) != 0
    }
}

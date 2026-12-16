//! AMD GPU architecture generation lookup by PCI device ID (`VendorId == 0x1002`),
//! used to gate generation-specific workarounds (e.g. RX 6000 async-compute guard)
//! without affecting RDNA 3 / RDNA 4 / NVIDIA / Intel GPUs.

use std::sync::atomic::{AtomicU8, Ordering};

/// Discrete AMD RDNA architecture generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AmdGen {
    Rdna1,
    Rdna2,
    Rdna3,
    Rdna4,
}

/// Identifies discrete AMD RDNA 1–4 PCI device IDs (`VendorId == 0x1002`).
pub(crate) fn generation(device_id: u32) -> Option<AmdGen> {
    match device_id {
        // RDNA 1 (Navi 10 / 12 / 14)
        0x7310..=0x731F | 0x7340..=0x734F | 0x7360..=0x736F => Some(AmdGen::Rdna1),
        // 0x73F0 is RX 7600M XT (Navi 33 / RDNA 3) despite sitting in 0x73xx.
        0x73F0 => Some(AmdGen::Rdna3),
        // RDNA 2 (Navi 21 / 22 / 23 / 24 — RX 6000)
        0x73A0..=0x73FF | 0x7420..=0x743F => Some(AmdGen::Rdna2),
        // RDNA 3 (Navi 31 / 32 / 33 — RX 7000)
        0x7440..=0x749F => Some(AmdGen::Rdna3),
        // RDNA 4 (Navi 48 / 44 — RX 9000)
        0x7550..=0x755F | 0x7590..=0x759F => Some(AmdGen::Rdna4),
        _ => None,
    }
}

/// Generation of the selected host adapter as set by [`set_host`]:
/// `0` = unknown / non-AMD, `1..=4` = RDNA 1..=4.
static HOST: AtomicU8 = AtomicU8::new(0);

/// Records the selected host adapter's PCI vendor and device IDs ahead of
/// queue creation so generation-specific defaults (such as [`host_is_rx6000`])
/// apply consistently.
pub(crate) fn set_host(vendor: u32, device: u32) {
    let n = match generation(device).filter(|_| vendor == 0x1002) {
        None => 0,
        Some(AmdGen::Rdna1) => 1,
        Some(AmdGen::Rdna2) => 2,
        Some(AmdGen::Rdna3) => 3,
        Some(AmdGen::Rdna4) => 4,
    };
    HOST.store(n, Ordering::Relaxed);
}

/// Whether the host device is an AMD RX 6000 card (RDNA 2) by PCI ID ([`set_host`]).
pub(crate) fn host_is_rx6000() -> bool {
    HOST.load(Ordering::Relaxed) == 2
}

/// Whether the host device is an AMD RX 9000 card (RDNA 4) by PCI ID ([`set_host`]).
pub(crate) fn host_is_rdna4() -> bool {
    HOST.load(Ordering::Relaxed) == 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_is_rx6000_identifies_rdna2_only() {
        assert_eq!(generation(0x73df), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x73f0), Some(AmdGen::Rdna3));
        assert_eq!(generation(0x7550), Some(AmdGen::Rdna4));
        set_host(0x1002, 0x73df); // RX 6700 XT (Navi 22)
        assert!(host_is_rx6000());
        assert!(!host_is_rdna4());
        set_host(0x1002, 0x73bf); // RX 6800 XT / 6900 XT (Navi 21)
        assert!(host_is_rx6000());
        assert!(!host_is_rdna4());
        set_host(0x1002, 0x73f0); // RX 7600M XT (Navi 33 / RDNA 3)
        assert!(!host_is_rx6000());
        assert!(!host_is_rdna4());
        set_host(0x1002, 0x747e); // RX 7800 XT (Navi 32 / RDNA 3)
        assert!(!host_is_rx6000());
        assert!(!host_is_rdna4());
        set_host(0x1002, 0x7550); // RX 9070 XT (Navi 48 / RDNA 4)
        assert!(!host_is_rx6000());
        assert!(host_is_rdna4());
        set_host(0x1002, 0x7590); // Navi 44 (RDNA 4)
        assert!(!host_is_rx6000());
        assert!(host_is_rdna4());
        set_host(0x10de, 0x73df); // non-AMD vendor with matching device id
        assert!(!host_is_rx6000());
        assert!(!host_is_rdna4());
        set_host(0x10de, 0x7550); // non-AMD vendor with RDNA 4 device id
        assert!(!host_is_rdna4());
        set_host(0, 0);
        assert!(!host_is_rx6000());
        assert!(!host_is_rdna4());
    }
}

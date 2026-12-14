//! Adapted from ka1qux/clancy-larp d2050385 (`LARP_HEAP_NONUNIFORM`).
//! The workaround is program-specific: forcing every dynamic index non-uniform
//! can crash the driver on other generations of Radeon hardware.

use super::super::{bitcode::V, by_hash, lower};
use std::sync::OnceLock;

const RDNA2_PROGRAM: u64 = 0x3e28_ebd6_128b_d351;

struct Policy {
    include_default: bool,
    hashes: Vec<u64>,
}

impl Policy {
    fn parse(value: &str) -> Self {
        let value = value.trim().to_ascii_lowercase();
        let mut hashes = Vec::new();
        let mut include_default = false;
        match value.as_str() {
            "off" | "0" | "none" | "false" | "no" => {}
            "on" | "1" | "true" | "yes" => hashes.push(RDNA2_PROGRAM),
            list => {
                for item in list.split(',').map(str::trim) {
                    if item == "default" {
                        include_default = true;
                    } else {
                        let digits = item.strip_prefix("0x").unwrap_or(item);
                        if digits.len() == 16
                            && digits.bytes().all(|b| b.is_ascii_hexdigit())
                            && let Ok(hash) = u64::from_str_radix(digits, 16)
                        {
                            hashes.push(hash);
                        }
                    }
                }
                // An empty or misspelled override keeps the host's conservative default.
                include_default |= hashes.is_empty();
            }
        }
        Self {
            include_default,
            hashes,
        }
    }

    fn applies(&self, hash: u64, amd: bool, rdna2: bool) -> bool {
        hash != 0
            && ((self.include_default && hash == RDNA2_PROGRAM && amd && rdna2)
                || self.hashes.contains(&hash))
    }

    /// Cache key reflecting the effective set of non-uniform program hashes on
    /// `(amd, rdna2)`: `None` when no program is affected (zero cache churn on
    /// RDNA 3/3.5/4, NVIDIA, and Intel), or a canonical sorted comma-separated
    /// lowercase hex list when at least one program is affected.
    fn cache_key(&self, amd: bool, rdna2: bool) -> Option<String> {
        let mut active: Vec<u64> = self.hashes.iter().copied().filter(|&h| h != 0).collect();
        if self.include_default && amd && rdna2 {
            active.push(RDNA2_PROGRAM);
        }
        if active.is_empty() {
            return None;
        }
        active.sort_unstable();
        active.dedup();
        Some(
            active
                .iter()
                .map(|h| format!("{h:016x}"))
                .collect::<Vec<_>>()
                .join(","),
        )
    }
}

#[cfg(test)]
thread_local! {
    /// For tests on this thread: overrides `LARP_HEAP_NONUNIFORM` policy without racing on env vars.
    pub(in crate::emit) static TEST_POLICY: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

fn policy() -> &'static Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    POLICY.get_or_init(|| Policy::parse(&std::env::var("LARP_HEAP_NONUNIFORM").unwrap_or_default()))
}

pub(super) fn for_index(index: V, per_lane: bool) -> bool {
    if per_lane || matches!(index, V::Const(_)) {
        return per_lane;
    }
    #[cfg(test)]
    if let Some(over) = TEST_POLICY.with(|p| p.borrow().clone()) {
        return Policy::parse(&over).applies(
            by_hash::current_hash(),
            lower::host_is_amd(),
            lower::host_is_rdna2(),
        );
    }
    policy().applies(
        by_hash::current_hash(),
        lower::host_is_amd(),
        lower::host_is_rdna2(),
    )
}

/// Effective `LARP_HEAP_NONUNIFORM` cache key for the current host GPU:
/// `None` on RDNA 3/3.5/4, NVIDIA, and Intel (unless overridden via env), or
/// the canonical sorted hex hash list (e.g. `Some("3e28ebd6128bd351")` on RDNA 2).
pub fn cache_key() -> Option<String> {
    policy().cache_key(lower::host_is_amd(), lower::host_is_rdna2())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTHER: u64 = 0x3e7c_51f5_a390_d0f0;

    #[test]
    fn constant_indices_and_explicit_lane_flags_are_preserved() {
        let _guard = by_hash::enter_hash(RDNA2_PROGRAM);
        assert!(!for_index(V::Const(0), false));
        assert!(for_index(V::Const(0), true));
        assert!(for_index(V::Inst(0), true));
    }

    #[test]
    fn defaults_are_specific_to_one_program_and_generation() {
        for value in ["", " Default ", "all", "3e28ebd6", "invalid"] {
            let policy = Policy::parse(value);
            // AMD RDNA 2: active for RDNA2_PROGRAM only.
            assert!(policy.applies(RDNA2_PROGRAM, true, true));
            assert!(!policy.applies(OTHER, true, true));
            // AMD RDNA 3/3.5/4 (`amd=true, rdna2=false`): inactive.
            assert!(!policy.applies(RDNA2_PROGRAM, true, false));
            // NVIDIA / Intel (`amd=false`): inactive even if rdna2 flag were set.
            assert!(!policy.applies(RDNA2_PROGRAM, false, true));
            assert!(!policy.applies(RDNA2_PROGRAM, false, false));
        }
    }

    #[test]
    fn explicit_programs_replace_or_extend_the_default() {
        assert!(!Policy::parse("OFF").applies(RDNA2_PROGRAM, true, true));
        let forced = Policy::parse("1");
        assert!(forced.applies(RDNA2_PROGRAM, false, false));
        assert!(!forced.applies(OTHER, true, true));
        let one = Policy::parse("0X3E7C51F5A390D0F0, garbage");
        assert!(one.applies(OTHER, false, false));
        assert!(!one.applies(RDNA2_PROGRAM, true, true));
        let both = Policy::parse("default, 3e7c51f5a390d0f0, 0000000000000000");
        assert!(both.applies(RDNA2_PROGRAM, true, true));
        assert!(!both.applies(RDNA2_PROGRAM, false, false));
        assert!(both.applies(OTHER, true, false));
        assert!(!both.applies(0, true, true));
    }

    #[test]
    fn cache_key_is_none_off_rdna2_and_canonical_when_active() {
        let default = Policy::parse("");
        // Zero cache churn on RDNA 3/4, NVIDIA, Intel.
        assert_eq!(default.cache_key(true, false), None);
        assert_eq!(default.cache_key(false, false), None);
        assert_eq!(default.cache_key(false, true), None);
        // Active on AMD RDNA 2.
        assert_eq!(
            default.cache_key(true, true).as_deref(),
            Some("3e28ebd6128bd351")
        );

        assert_eq!(Policy::parse("off").cache_key(true, true), None);
        assert_eq!(
            Policy::parse("1").cache_key(false, false).as_deref(),
            Some("3e28ebd6128bd351")
        );

        let both = Policy::parse("3e7c51f5a390d0f0, default, 0x3e7c51f5a390d0f0, 0000000000000000");
        assert_eq!(
            both.cache_key(true, true).as_deref(),
            Some("3e28ebd6128bd351,3e7c51f5a390d0f0")
        );
        assert_eq!(
            both.cache_key(true, false).as_deref(),
            Some("3e7c51f5a390d0f0")
        );
    }

    #[test]
    fn live_gating_distinguishes_rdna2_from_rdna4_and_nvidia() {
        if std::env::var_os("LARP_HEAP_NONUNIFORM").is_some() {
            return;
        }
        struct Reset {
            amd: Option<bool>,
            rdna2: Option<bool>,
            rdna4: Option<bool>,
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                lower::TEST_HOST_AMD.set(self.amd);
                lower::TEST_HOST_AMD_RDNA2.set(self.rdna2);
                lower::TEST_HOST_AMD_RDNA4.set(self.rdna4);
            }
        }
        let _reset = Reset {
            amd: lower::TEST_HOST_AMD.get(),
            rdna2: lower::TEST_HOST_AMD_RDNA2.get(),
            rdna4: lower::TEST_HOST_AMD_RDNA4.get(),
        };
        let _hash = by_hash::enter_hash(RDNA2_PROGRAM);

        // AMD RDNA 2 -> non-uniform enabled + cache key present.
        lower::TEST_HOST_AMD.set(Some(true));
        lower::TEST_HOST_AMD_RDNA2.set(Some(true));
        lower::TEST_HOST_AMD_RDNA4.set(Some(false));
        assert!(for_index(V::Inst(0), false));
        assert_eq!(cache_key().as_deref(), Some("3e28ebd6128bd351"));

        // AMD RDNA 4 -> stays uniform + cache key None.
        lower::TEST_HOST_AMD.set(Some(true));
        lower::TEST_HOST_AMD_RDNA2.set(Some(false));
        lower::TEST_HOST_AMD_RDNA4.set(Some(true));
        assert!(!for_index(V::Inst(0), false));
        assert_eq!(cache_key(), None);

        // NVIDIA / Intel -> stays uniform + cache key None.
        lower::TEST_HOST_AMD.set(Some(false));
        lower::TEST_HOST_AMD_RDNA2.set(Some(false));
        lower::TEST_HOST_AMD_RDNA4.set(Some(false));
        assert!(!for_index(V::Inst(0), false));
        assert_eq!(cache_key(), None);
    }
}

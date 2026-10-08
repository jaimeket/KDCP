use std::sync::atomic::{AtomicU64, Ordering};

use uuid::Uuid;

/// Source of UUIDs for CPLs, PKLs, assets and keys.
///
/// Production code uses [`RandomIds`]; tests use [`SequentialIds`] so XML output is stable
/// enough for golden-file comparison.
pub trait IdGen: Send + Sync {
    fn new_uuid(&self) -> Uuid;
}

/// Random version 4 UUIDs.
#[derive(Debug, Default, Clone, Copy)]
pub struct RandomIds;

impl IdGen for RandomIds {
    fn new_uuid(&self) -> Uuid {
        Uuid::new_v4()
    }
}

/// Deterministic UUIDs `00000000-0000-4000-8000-<counter>`, for tests.
#[derive(Debug, Default)]
pub struct SequentialIds {
    next: AtomicU64,
}

impl SequentialIds {
    pub fn starting_at(n: u64) -> Self {
        Self {
            next: AtomicU64::new(n),
        }
    }
}

impl IdGen for SequentialIds {
    fn new_uuid(&self) -> Uuid {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        // Keep the v4 version and RFC 4122 variant bits so the IDs look valid to validators.
        Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 | (n as u128 & 0xffff_ffff_ffff))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequential_ids_are_valid_v4_and_ordered() {
        let ids = SequentialIds::starting_at(1);
        let a = ids.new_uuid();
        let b = ids.new_uuid();
        assert_eq!(a.to_string(), "00000000-0000-4000-8000-000000000001");
        assert_eq!(b.to_string(), "00000000-0000-4000-8000-000000000002");
        assert_eq!(a.get_version_num(), 4);
        assert_eq!(a.get_variant(), uuid::Variant::RFC4122);
    }

    #[test]
    fn random_ids_differ() {
        assert_ne!(RandomIds.new_uuid(), RandomIds.new_uuid());
    }
}

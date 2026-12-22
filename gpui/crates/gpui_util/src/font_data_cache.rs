use crate::collections::FxHashMap;
use std::{hash::Hash, sync::Arc};

/// Bounded storage for native text backends that must copy font bytes.
pub struct FontDataCache<K> {
    files: FxHashMap<K, Arc<Vec<u8>>>,
    remaining: usize,
}

impl<K> Default for FontDataCache<K> {
    fn default() -> Self {
        Self {
            files: FxHashMap::default(),
            remaining: 64 * 1024 * 1024,
        }
    }
}

impl<K: Eq + Hash> FontDataCache<K> {
    /// Looks up a previously copied file by its native identity.
    pub fn get(&self, key: &K) -> Option<Arc<Vec<u8>>> {
        self.files.get(key).cloned()
    }

    /// Publishes a file loaded outside the backend lock. Reuse a concurrent
    /// load if it won the race, and return oversized files without caching them.
    pub fn insert(&mut self, key: K, bytes: Vec<u8>) -> Arc<Vec<u8>> {
        if let Some(cached) = self.get(&key) {
            return cached;
        }
        let bytes = Arc::new(bytes);
        if bytes.len() <= self.remaining {
            self.remaining -= bytes.len();
            self.files.insert(key, bytes.clone());
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_racing_insert_reuses_the_winner_without_spending_the_budget_twice() {
        let mut cache = FontDataCache {
            remaining: 4,
            ..Default::default()
        };
        let first = cache.insert(1, vec![1; 2]);
        let racing = cache.insert(1, vec![1; 2]);
        assert!(Arc::ptr_eq(&first, &racing));
        assert_eq!(*cache.insert(2, vec![2; 3]), [2; 3]);
        assert!(cache.get(&2).is_none());
        let exact = cache.insert(3, vec![3; 2]);
        assert!(Arc::ptr_eq(&exact, &cache.get(&3).unwrap()));
        assert!(Arc::ptr_eq(&first, &cache.get(&1).unwrap()));
    }
}

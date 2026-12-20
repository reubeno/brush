//! Per-thread caches of parse results.
//!
//! Each thread keeps its own cache, so shells running on many threads at once
//! never wait on each other.

use std::cell::RefCell;
use std::hash::Hash;
use std::thread::LocalKey;

use cached::{Cached, LruCache};

/// Maximum number of entries kept per thread.
const MAX_ENTRIES: usize = 64;

/// Maximum approximate bytes of keys and values kept per thread.
///
/// Entries are weighed by the [`Weigh`] function given to [`new`], so this only
/// bounds what that function accounts for.
const MAX_BYTES: usize = 1024 * 1024;

/// Estimates how many bytes a cached key and value retain.
pub(crate) type Weigh<K, V> = fn(&K, &V) -> usize;

pub(crate) struct CacheInner<K, V> {
    lru: LruCache<K, V>,
    weigh: Weigh<K, V>,
}

/// A per-thread cache, declared with `thread_local!` and built by [`new`]. It is
/// `None` if the cache could not be built, and every parse then runs uncached.
pub(crate) type Cache<K, V> = RefCell<Option<CacheInner<K, V>>>;

/// Builds a cache of at most [`MAX_ENTRIES`] entries and [`MAX_BYTES`] bytes.
pub(crate) fn new<K: Hash + Eq + Clone, V: Clone>(weigh: Weigh<K, V>) -> Cache<K, V> {
    let lru = LruCache::builder().max_size(MAX_ENTRIES).build().ok();
    RefCell::new(lru.map(|lru| CacheInner { lru, weigh }))
}

/// Returns the cached value for `key`, or parses it and caches the value if the
/// parse succeeds.
///
/// Caching is best effort: if the thread-local has been destroyed, or the cache
/// cannot be borrowed, the parse simply runs uncached.
pub(crate) fn get_or_parse<K, V, E>(
    cache: &'static LocalKey<Cache<K, V>>,
    key: K,
    parse: impl FnOnce() -> Result<V, E>,
) -> Result<V, E>
where
    K: Hash + Eq + Clone,
    V: Clone,
{
    let hit = cache
        .try_with(|cell| {
            let mut cell = cell.try_borrow_mut().ok()?;
            let cache = cell.as_mut()?;
            cache.lru.cache_get(&key).cloned()
        })
        .ok()
        .flatten();
    if let Some(value) = hit {
        return Ok(value);
    }

    let value = parse()?;

    let _ = cache.try_with(|cell| {
        let Ok(mut cell) = cell.try_borrow_mut() else {
            return;
        };
        let Some(cache) = cell.as_mut() else {
            return;
        };
        let weigh = cache.weigh;
        if weigh(&key, &value) > MAX_BYTES {
            return;
        }

        cache.lru.cache_set(key, value.clone());

        // Entries come most recently used first, so dropping the rest once the
        // budget is exceeded evicts the least recently used ones.
        let mut bytes = 0;
        cache.lru.retain(|key, value| {
            bytes += weigh(key, value);
            bytes <= MAX_BYTES
        });
    });

    Ok(value)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn counted_parse(count: &Cell<usize>, value: &str) -> String {
        count.set(count.get() + 1);
        value.to_owned()
    }

    #[test]
    fn repeated_keys_hit_the_cache() {
        thread_local! {
            static CACHE: Cache<String, String> = new(|key, value| key.len() + value.len());
        }
        let count = Cell::new(0);
        let parse = || Ok::<_, ()>(counted_parse(&count, "value"));

        assert_eq!(
            get_or_parse(&CACHE, "key".to_owned(), parse),
            Ok("value".to_owned())
        );
        assert_eq!(
            get_or_parse(&CACHE, "key".to_owned(), parse),
            Ok("value".to_owned())
        );
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn oversized_entries_are_not_cached() {
        thread_local! {
            static CACHE: Cache<String, String> = new(|_, _| MAX_BYTES + 1);
        }
        let count = Cell::new(0);
        let parse = || Ok::<_, ()>(counted_parse(&count, "value"));

        assert_eq!(
            get_or_parse(&CACHE, "key".to_owned(), parse),
            Ok("value".to_owned())
        );
        assert_eq!(
            get_or_parse(&CACHE, "key".to_owned(), parse),
            Ok("value".to_owned())
        );
        assert_eq!(count.get(), 2);
    }

    #[test]
    fn the_byte_budget_evicts_least_recently_used_entries() {
        thread_local! {
            static CACHE: Cache<usize, usize> = new(|_, _| MAX_BYTES / 2 + 1);
        }
        let count = Cell::new(0);
        let parse = |value| {
            let count = &count;
            move || {
                count.set(count.get() + 1);
                Ok::<_, ()>(value)
            }
        };

        assert_eq!(get_or_parse(&CACHE, 1, parse(10)), Ok(10));
        assert_eq!(get_or_parse(&CACHE, 2, parse(20)), Ok(20));
        // The first entry was evicted to make room for the second.
        assert_eq!(get_or_parse(&CACHE, 1, parse(10)), Ok(10));
        assert_eq!(count.get(), 3);
    }
}

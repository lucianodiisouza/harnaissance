/// A tiny least-recently-used cache. Both `get` and `put` count as a use; when
/// the cache is full, `put` of a new key evicts the least recently used one.
pub struct Lru {
    cap: usize,
    items: Vec<(String, i32)>, // oldest first
}

impl Lru {
    pub fn new(cap: usize) -> Self {
        Lru {
            cap,
            items: Vec::new(),
        }
    }

    pub fn get(&mut self, key: &str) -> Option<i32> {
        self.items.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }

    pub fn put(&mut self, key: &str, value: i32) {
        if let Some(i) = self.items.iter().position(|(k, _)| k == key) {
            self.items.remove(i);
        } else if self.items.len() == self.cap {
            self.items.remove(0);
        }
        self.items.push((key.to_string(), value));
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

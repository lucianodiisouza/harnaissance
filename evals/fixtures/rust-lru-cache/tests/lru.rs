use rust_lru::Lru;

#[test]
fn evicts_the_oldest_entry() {
    let mut c = Lru::new(2);
    c.put("a", 1);
    c.put("b", 2);
    c.put("c", 3);
    assert_eq!(c.get("a"), None);
    assert_eq!(c.get("c"), Some(3));
    assert_eq!(c.len(), 2);
}

#[test]
fn a_read_counts_as_a_use() {
    let mut c = Lru::new(2);
    c.put("a", 1);
    c.put("b", 2);
    assert_eq!(c.get("a"), Some(1));
    c.put("c", 3);
    assert_eq!(c.get("b"), None);
    assert_eq!(c.get("a"), Some(1));
}

#[test]
fn overwriting_keeps_one_entry() {
    let mut c = Lru::new(2);
    c.put("a", 1);
    c.put("a", 5);
    assert_eq!(c.len(), 1);
    assert_eq!(c.get("a"), Some(5));
}

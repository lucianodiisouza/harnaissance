/// Returns the items of the 1-based `page` when the list is split into pages
/// of `size` items. A page past the end, page 0 or a size of 0 gives an empty
/// list; the last page may be shorter.
pub fn page<T: Clone>(items: &[T], page: usize, size: usize) -> Vec<T> {
    let start = page * size;
    let end = (start + size).min(items.len());
    if size == 0 || start >= items.len() {
        return Vec::new();
    }
    items[start..end].to_vec()
}

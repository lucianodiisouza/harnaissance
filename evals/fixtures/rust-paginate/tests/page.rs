use rust_paginate::page;

#[test]
fn first_page_starts_at_the_first_item() {
    assert_eq!(page(&[1, 2, 3, 4, 5], 1, 2), vec![1, 2]);
}

#[test]
fn last_page_may_be_short() {
    assert_eq!(page(&[1, 2, 3, 4, 5], 3, 2), vec![5]);
}

#[test]
fn out_of_range_is_empty() {
    assert!(page(&[1, 2, 3], 0, 2).is_empty());
    assert!(page(&[1, 2, 3], 3, 2).is_empty());
    assert!(page(&[1, 2, 3], 1, 0).is_empty());
}

use xenonc::source::Span;

#[test]
fn to_covers_both_spans_in_any_order() {
    let a = Span::new(4, 8);
    let b = Span::new(1, 5);
    assert_eq!(a.to(b), Span::new(1, 8));
    assert_eq!(b.to(a), Span::new(1, 8));
}

use xenonc::source::SourceMap;

#[test]
fn files_get_disjoint_offsets_even_when_empty() {
    let mut map = SourceMap::default();
    let a = map.add("a.xe", "fn f() {}".to_owned());
    let empty = map.add("empty.xe", String::new());
    let b = map.add("b.xe", "x\ny".to_owned());
    assert_eq!(map.file(a).base, 0);
    assert_eq!(map.file(empty).base, 10);
    assert_eq!(map.file(b).base, 11);
    assert_eq!(map.locate(Span::new(3, 4)), Some((a, Span::new(3, 4))));
    // The end-of-file position belongs to its file.
    assert_eq!(map.locate(Span::new(9, 9)), Some((a, Span::new(9, 9))));
    assert_eq!(
        map.locate(Span::new(10, 10)),
        Some((empty, Span::new(0, 0)))
    );
    assert_eq!(map.locate(Span::new(13, 14)), Some((b, Span::new(2, 3))));
    assert_eq!(map.file(b).line_of(2), 2);
    assert_eq!(map.locate(Span::new(15, 15)), None);
}

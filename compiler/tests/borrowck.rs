//! Tests for the borrow check: exclusive `&mut`, shared `&T`, reborrows,
//! two-phase arguments, places, control flow, calls, and references that
//! outlive what they refer to.
//!
//! Each case comes as a pair: a program the check accepts, and a close
//! one it rejects, with the full message and the labels of the error.

use xenonc::middle::mir::analysis::{
    AnalysisError, AnalysisErrors, BorrowMode, analyze_program, analyze_program_with_mode,
};
use xenonc::middle::mir::{MirProgram, build_mir};
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::check_program;
use xenonc::{frontend::lexer::lex, frontend::parser::Parser};

const TARGET: TargetSpec = TargetSpec::new(64);

/// Types and functions the cases share.
const PRELUDE: &str = "struct Node { i32 value; i32 other; }\n\
    struct Rect { i32 width; i32 height; }\n\
    struct Outer { Rect a; Rect b; }\n\
    struct List { [4]u32 items; u32 length; }\n\
    impl List {\n\
        fn push(&mut self, u32 v) { self.length = v; }\n\
        fn len(&self) -> u32 { return self.length; }\n\
    }\n\
    struct C { &i32 cur; }\n\
    struct V { &i32 r; }\n\
    struct W { V v; }\n\
    struct P { i32 x; }\n\
    impl P {\n\
        fn unit() -> P { return P(x = 1); }\n\
        fn get(&self) -> &i32 { return @self.x; }\n\
    }\n\
    fn touch(&mut Node n) { n.value = 1; }\n\
    fn both(&mut Node a, &mut Node b) { a.value = b.value; }\n\
    fn grow(&mut List l) -> u32 { l.length += 1; return l.length; }\n\
    fn first_of(&[2]i32 a) -> &i32 { return @a[0]; }\n\
    fn store(&mut C c, &i32 r) { c.cur = r; }\n\
    fn wrap_v(&i32 r) -> V { return V(r = r); }\n\
    fn sum1([1]&mut i32 a) -> i32 { return a[0]; }\n\
    fn read_i(i32 v) { }\n";

fn built(src: &str) -> MirProgram {
    let src = format!("{PRELUDE}{src}");
    let tokens = lex(&src).expect("lexing should succeed");
    let ast = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let thir = check_program(&ast, &TARGET)
        .unwrap_or_else(|error| panic!("type checking should succeed: {error:?}\n{src}"));
    build_mir(&thir).expect("MIR construction should succeed")
}

/// The programs the precise check accepts and the old whole-value mode
/// rejects, each with why accepting it is sound. A test case names its
/// entry with [`accepts_newly`]; a probe of `tests/borrowck_probes` is
/// named by its file name. Any other difference between the two modes
/// fails a test.
const NEWLY_ACCEPTED: &[(&str, &str)] = &[
    (
        "index_into_a_view_of_a_range",
        "`s[0][0]` of `@a[1 until 2]` is `a[1][0]`, which holds a constant address, not \
         `@local`",
    ),
    // Slices: a range with constant bounds borrows those elements only.
    (
        "element_beside_a_mut_slice",
        "`a[2]` and `a[3]` are outside `@a[0 until 2]`",
    ),
    (
        "index_inside_a_range",
        "`@a[1 until 3][1]` is `a[2]`, not `a[1]`",
    ),
    (
        "slice_of_a_slice_beside_an_element",
        "`t` reborrows `s[0 until 2]`; `s[3]` is outside it",
    ),
    // Per-field loans: a loan carried by a part of a view that is not
    // read again is not live, and assigning a part drops what it carried.
    (
        "pair_other_field_unused",
        "`p.b` carries the loan on `y` and is never read again; `p.a` carries only `x`'s",
    ),
    (
        "reference_field_replaced",
        "after `v.r = @y` no part of `v` holds `@x`; copies taken before carry it on their own",
    ),
    (
        "reference_field_replaced_on_both_branches",
        "every path to `x = 1` assigns `v.r`, so the union at the join has no loan on `x`",
    ),
    (
        "nested_reference_field_replaced",
        "`o.a.r` is replaced and `o.b.r` points to `y`: no part of `o` holds `@x`",
    ),
    (
        "tuple_reference_field_replaced",
        "`t.0` is replaced and `t.1` points to `y`: no part of `t` holds `@x`",
    ),
    (
        "constant_element_reference_field_replaced",
        "`arr[0].r` is a constant element, replaced exactly; `arr[1].r` points to `y`",
    ),
    (
        "one_field_of_a_view_read",
        "only `s.a` is read after `y = 5`, and it holds `@x` alone",
    ),
    (
        "reference_field_of_a_call_result_replaced",
        "`v`'s loan on `x` came whole from `id`; split into fields, only `v.r` can hold it, \
         and `v.r = @y` replaces it",
    ),
    (
        "field_loaded_through_a_reference",
        "`q` copies `s.a` through `rs`, so it carries only `@x`; `rs` is not used again",
    ),
    // Results borrow only the parts of their arguments' targets they may
    // point into: the summary records every place a returned reference may
    // be made, joined over every path, so a write elsewhere cannot touch
    // what the result points to.
    (
        "count_result_then_items_written",
        "`count_ref` can only return `@self.count`; `b.items` is disjoint from `b.count`",
    ),
    (
        "address_result",
        "`items_ref` returns `@self.items` alone; `b.count` is disjoint from it",
    ),
    (
        "element_result",
        "`first_ref` returns an element of `self.items`; `b.count` is outside `b.items`",
    ),
    (
        "alias_result",
        "the local `r` only holds `@self.items`, so the result points there alone",
    ),
    (
        "nested_result",
        "`items_nested` returns what `items_ref` does, `@self.items` only",
    ),
    (
        "recursive_result",
        "every path of `deep_items` returns `@b.items[0]` or what its recursion does",
    ),
    (
        "struct_field_result",
        "`h.r` holds `@b.items` and `h.k` no reference: nothing of `h` points to `b.count`",
    ),
    (
        "parameter_copy_result",
        "`s` only ever holds `self`, so `@s.count` points into `self.count` alone",
    ),
    (
        "recursive_count_result",
        "`deep` returns `@b.count` or what its recursion returns: never into `b.items`",
    ),
    (
        "mutually_recursive_count_result",
        "`even` and `odd` only return `@b.count`, through each other",
    ),
    (
        "view_of_two_parameters",
        "`t.x` points into `a.x` and `t.y` into `b.x`: the `other` fields are disjoint",
    ),
    (
        "result_loaded_from_a_field",
        "`get` returns what `h.r` holds, a loan of `x` and nothing of `h.k`",
    ),
    // Held views: a result, or a reference stored by a callee, that is a
    // copy of a shared view found in an argument's target borrows what the
    // view does, not the argument.
    (
        "field_replaced_after_a_copy_of_it",
        "`get` returns a copy of `h.r`: it points to `x`, wherever `h.r` points later",
    ),
    (
        "held_str",
        "`word` returns a copy of `p.src`, a literal: nothing done to `p` changes the text",
    ),
    (
        "held_reference",
        "`next` returns a copy of `p.r`, which points to `x`; only `p.pos` is written",
    ),
    (
        "held_part_of_a_view",
        "`@self.src[i until j]` points into the text `p.src` views, not into `p`",
    ),
    (
        "held_in_a_struct",
        "the `Token` holds part of the text `p.src` views, and nothing of `p`",
    ),
    (
        "held_through_a_mut_parameter",
        "`p` is a `&mut P` itself: the caller's caller lent the text, and `p` keeps nothing",
    ),
    (
        "held_view_moved_to_another_field",
        "`mark` copies `p.src` into `p.tok`: `p` holds the text twice, never itself",
    ),
    (
        "held_view_advanced",
        "`p.src = @p.src[1 to last]` points into the text, so `p` does not refer to itself",
    ),
    (
        "held_token_stored_and_returned",
        "`self.tok` is a copy of a view of the text, and the result a copy of `self.tok`",
    ),
    (
        "held_by_an_embedded_struct",
        "`self.lex.src` is a field of a field: the result is a copy of the view there",
    ),
    (
        "held_through_recursion",
        "every `return` of `skip` is a copy of `self.src`, directly or by calling itself",
    ),
    (
        "held_returned_after_the_struct_ends",
        "the text outlives `p`: `first` returns what it was given, not a part of `p`",
    ),
    (
        "view_behind_a_reference_beside_a_mut_call",
        "`t` points into the text: `p.bump()` changes `p`, which leads there, not the text",
    ),
    // Probes of `tests/borrowck_probes`.
    ("field_pair_other_unused", "as `pair_other_field_unused`"),
    ("field_view_replace", "as `reference_field_replaced`"),
    (
        "field_copy_out_unused",
        "`q`, the reborrow of `v.r`, is last used before `v.r` is replaced",
    ),
    (
        "field_kill_both_branches",
        "as `reference_field_replaced_on_both_branches`",
    ),
    (
        "field_kill_then_continue_always",
        "`v.r = @z` after the loop replaces whatever the loop left",
    ),
    (
        "field_nested_replace",
        "as `nested_reference_field_replaced`",
    ),
    ("field_tuple_replace", "as `tuple_reference_field_replaced`"),
    (
        "field_array_const_replace",
        "as `constant_element_reference_field_replaced`",
    ),
    ("field_shared_read_one", "as `one_field_of_a_view_read`"),
    (
        "load_through_ref_field",
        "as `field_loaded_through_a_reference`",
    ),
    (
        "result_count_then_items",
        "as `count_result_then_items_written`",
    ),
    ("result_items_then_count", "as `address_result`"),
    ("result_first_then_count", "as `element_result`"),
    ("result_alias_then_count", "as `alias_result`"),
    ("result_nested_then_count", "as `nested_result`"),
    ("result_struct_field_then_count", "as `struct_field_result`"),
    ("result_recursive_then_items", "as `recursive_count_result`"),
    (
        "result_mutual_then_items",
        "as `mutually_recursive_count_result`",
    ),
    (
        "result_two_params_other_fields",
        "as `view_of_two_parameters`",
    ),
    (
        "result_loaded_field_other",
        "as `result_loaded_from_a_field`",
    ),
];

/// Programs rejected on purpose since a `&mut` argument is exclusive over
/// every part its callee touches, read or written, when it is handed over
/// (both modes reject them; before, a part the callee only read was
/// checked as a read). Each is named as its test case, or as
/// `probe::function` for a function of a probe, with what it does wrong.
/// [`rejects_newly`] and `probes_only_gain_in_precision` check that each
/// is rejected.
const NEWLY_REJECTED: &[(&str, &str)] = &[
    (
        "mut_argument_beside_a_shared_loan",
        "`peek` gets a `&mut` to `n` while `s`, a `&` to it, is used again",
    ),
    (
        "mut_argument_while_reserved",
        "`peek(a)` takes `a` `&mut` while `add` holds its reservation of `a`",
    ),
    (
        "mut_method_reading_the_walked_array",
        "`first_mut` gets `&mut b`, touching `b.items`, while the loop reads them",
    ),
    (
        "pr64_B2::ok2",
        "`put(n, peek(n))`: `peek` takes `n` `&mut` while `put` holds its reservation",
    ),
];

/// Asserts that the borrow check rejects `src` with `message` and
/// `labels`, a program that is rejected on purpose since `&mut` arguments
/// are exclusive over what the callee reads: `name` must be in
/// [`NEWLY_REJECTED`].
fn rejects_newly(name: &str, src: &str, message: &str, labels: &[&str]) {
    assert!(
        NEWLY_REJECTED.iter().any(|(listed, _)| *listed == name),
        "`{name}` is not in `NEWLY_REJECTED`"
    );
    rejects(src, message, labels);
}

/// Asserts that the old whole-value mode reports an error at the site of
/// each error of `errors`, the precise check's errors for `program`.
fn assert_old_errors_too(program: &MirProgram, errors: &AnalysisErrors, what: &str) {
    let mut old = program.clone();
    let Err(old) = analyze_program_with_mode(&mut old, &TARGET, BorrowMode::Whole) else {
        panic!("rejected by the precise check, accepted by the old one\n{what}");
    };
    let sites: Vec<_> = old
        .0
        .iter()
        .map(|error| (&error.function, error.span))
        .collect();
    for error in &errors.0 {
        assert!(
            sites.contains(&(&error.function, error.span)),
            "the precise check reports `{}`, which the old one does not\n{what}",
            error.kind
        );
    }
}

/// Whether the borrow check in `mode` accepts `src`.
fn accepted_in(src: &str, mode: BorrowMode) -> bool {
    let mut program = built(src);
    analyze_program_with_mode(&mut program, &TARGET, mode).is_ok()
}

/// Asserts that the borrow check accepts `src`, and that the old
/// whole-value mode does too: a program only the precise check accepts
/// goes through [`accepts_newly`].
fn accepts(src: &str) {
    let mut program = built(src);
    if let Err(errors) = analyze_program(&mut program, &TARGET) {
        panic!("expected no error in\n{src}\nfound {errors}");
    }
    assert!(
        accepted_in(src, BorrowMode::Whole),
        "accepted only by the precise check: use `accepts_newly` with an entry \
         of `NEWLY_ACCEPTED`\n{src}"
    );
}

/// Asserts that the borrow check accepts `src` and that the old
/// whole-value mode rejects it: `name` must be in [`NEWLY_ACCEPTED`], with
/// why accepting it is sound.
fn accepts_newly(name: &str, src: &str) {
    assert!(
        NEWLY_ACCEPTED.iter().any(|(listed, _)| *listed == name),
        "`{name}` is not in `NEWLY_ACCEPTED`"
    );
    let mut program = built(src);
    if let Err(errors) = analyze_program(&mut program, &TARGET) {
        panic!("expected no error in `{name}`\n{src}\nfound {errors}");
    }
    assert!(
        !accepted_in(src, BorrowMode::Whole),
        "`{name}` is accepted by the old mode too: use `accepts`\n{src}"
    );
}

/// The first error the analysis reports for `src`. The old whole-value
/// mode must reject it too: the precise check only accepts more.
fn first_error(src: &str) -> AnalysisError {
    let mut program = built(src);
    let errors =
        analyze_program(&mut program, &TARGET).expect_err(&format!("expected an error in\n{src}"));
    assert_old_errors_too(&built(src), &errors, src);
    errors.0.into_iter().next().expect("at least one error")
}

/// Asserts that `src` is rejected with `message`, and labels `labels` in
/// that order.
fn rejects(src: &str, message: &str, labels: &[&str]) {
    let error = first_error(src);
    assert_eq!(error.kind.to_string(), message, "{src}");
    let found: Vec<&str> = error
        .labels
        .iter()
        .map(|label| label.message.as_str())
        .collect();
    assert_eq!(found, labels, "{src}");
}

/// `body` as the body of `fn main() -> u8`, with a few variables.
fn main_with(body: &str) -> String {
    format!(
        "fn main(bool c, u32 i, u32 j) -> u8 {{ var i32 x = 1; var i32 y = 2; \
         var Node n = Node(value = 1, other = 2); var [4]i32 a = [1, 2, 3, 4]; \
         {body} return 0; }}"
    )
}

const BORROWED_MUT_HERE: &str = "`x` is borrowed exclusively (`&mut`) here";
const USED_AGAIN: &str = "because the borrow is used again here";

// ── Overlapping loans ──────────────────────────────────────────────────────────

#[test]
fn two_mut_loans_may_not_overlap() {
    accepts(&main_with(
        "let &mut i32 p = @x; p = 2; let &mut i32 q = @x; q = 3;",
    ));
    rejects(
        &main_with("let &mut i32 p = @x; let &mut i32 q = @x; q = 3; p = 2;"),
        "cannot borrow `x` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            BORROWED_MUT_HERE,
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn shared_and_mut_loans_may_not_overlap() {
    accepts(&main_with(
        "let &i32 s = @x; let i32 z = s; let &mut i32 m = @x; m = 1;",
    ));
    rejects(
        &main_with("let &i32 s = @x; let &mut i32 m = @x; m = 1; let i32 z = s;"),
        "cannot borrow `x` exclusively (`&mut`) while it is borrowed",
        &[
            "`x` is borrowed here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
    rejects(
        &main_with("let &mut i32 m = @x; let &i32 s = @x; m = 1; let i32 z = s;"),
        "cannot borrow `x` while it is borrowed exclusively (`&mut`)",
        &[
            BORROWED_MUT_HERE,
            "so it can't be borrowed here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn shared_loans_may_overlap() {
    accepts(&main_with(
        "let &i32 s = @x; let &i32 t = @x; let &i32 u = s; let i32 z = s + t + u + x;",
    ));
}

#[test]
fn the_original_is_not_used_while_a_mut_loan_is_live() {
    accepts(&main_with(
        "let &mut i32 m = @x; m = 1; let i32 z = x; x = 4;",
    ));
    rejects(
        &main_with("let &mut i32 m = @x; let i32 z = x; m = 1;"),
        "cannot read `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be read here", USED_AGAIN],
    );
    rejects(
        &main_with("let &mut i32 m = @x; x = 4; m = 1;"),
        "cannot write `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be written here", USED_AGAIN],
    );
    rejects(
        &main_with("let &i32 s = @x; x = 4; let i32 z = s;"),
        "cannot write `x` while it is borrowed",
        &[
            "`x` is borrowed here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
}

// ── Reborrows ─────────────────────────────────────────────────────────────────

#[test]
fn copying_a_mut_reference_reborrows_it() {
    accepts("fn f(&mut Node a) { var &mut Node b = a; b.value = 5; a.value = 6; }");
    rejects(
        "fn f(&mut Node a) { var &mut Node b = a; a.value = 6; b.value = 5; }",
        "cannot write `a.value` while `a` is borrowed exclusively (`&mut`)",
        &[
            "`a` is borrowed exclusively (`&mut`) here",
            "so `a.value` can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn reborrows_form_a_stack() {
    accepts(
        "fn f(&mut Node a) { var &mut Node b = a; var &mut Node c = b; \
         c.value = 1; b.value = 2; a.value = 3; }",
    );
    rejects(
        "fn f(&mut Node a) { var &mut Node b = a; var &mut Node c = b; \
         b.value = 2; c.value = 1; }",
        "cannot write `b.value` while `b` is borrowed exclusively (`&mut`)",
        &[
            "`b` is borrowed exclusively (`&mut`) here",
            "so `b.value` can't be written here",
            USED_AGAIN,
        ],
    );
    // `c` depends on `b`'s loan of `a`, so `a` waits for `c` too.
    rejects(
        "fn f(&mut Node a) { var &mut Node b = a; var &mut Node c = b; \
         a.value = 3; c.value = 1; }",
        "cannot write `a.value` while `a` is borrowed exclusively (`&mut`)",
        &[
            "`a` is borrowed exclusively (`&mut`) here",
            "so `a.value` can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_mut_reference_may_be_passed_again_after_the_call() {
    accepts("fn f(&mut Node a) { touch(a); touch(a); a.value = 2; }");
    rejects(
        "fn f(&mut Node a) { both(a, a); }",
        "cannot borrow `a` exclusively (`&mut`) while it is already borrowed exclusively",
        // Both loans are the call's own: no later use to show.
        &[
            "`a` is also passed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here: `both` writes `a.value`",
        ],
    );
}

#[test]
fn a_shared_reference_read_through_a_reference_keeps_only_its_own_loans() {
    // Copying a `&T` out through the loop's reference to `t` yields the
    // reference stored in `t`, which points into the caller's memory.
    accepts("fn f(([1]&i32,) t) -> &i32 { for &i32 x in t.0 { return x; } return t.0[0]; }");
    accepts("fn f([1]&i32 t) -> &i32 { let &[1]&i32 r = @t; return r[0]; }");
}

#[test]
fn assigning_a_reference_ends_the_reborrows_through_it() {
    accepts(&main_with(
        "var &mut i32 p = @x; let &mut i32 q = p; p = @y; p = 3; q = 4; \
         var &mut i32 r = @x; r = r; r = 5;",
    ));
    accepts(
        "fn id(&mut i32 v) -> &mut i32 { return v; }\n\
         fn f() -> i32 { var i32 x = 1; var &mut i32 r = @x; r = id(r); return r; }",
    );
    // The copy keeps the loan of what `p` referred to.
    rejects(
        &main_with("var &mut i32 p = @x; let &mut i32 q = p; p = @y; x = 5; q = 4;"),
        "cannot write `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be written here", USED_AGAIN],
    );
}

#[test]
fn a_mut_reference_may_not_be_copied_out_through_a_shared_one() {
    let cell = "struct Cell { &mut i32 r; }\n";
    accepts(&format!(
        "{cell}fn f(&mut Cell c) -> i32 {{ let &mut i32 m = c.r; m = 1; \
         let &i32 s = c.r; return s; }}"
    ));
    // Through two copies of a `&`, both would write `x`.
    rejects(
        &format!(
            "{cell}fn f() -> i32 {{ var i32 x = 1; var Cell c = Cell(r = @x); \
             let &Cell s = @c; let &Cell t = s; let &mut i32 p = s.r; \
             let &mut i32 q = t.r; p = 2; q = 3; return p; }}"
        ),
        "cannot copy the `&mut` in `s.r`: it is reached through `s`, which is read-only (`&`)",
        &["copied here"],
    );
}

#[test]
fn copying_a_shared_reference_copies_its_loan() {
    accepts("fn f(&i32 r) -> i32 { let &i32 s = r; let &i32 t = r; return s + t + r; }");
}

// ── Two-phase arguments ─────────────────────────────────────────────────────

#[test]
fn a_mut_receiver_is_reserved_while_the_arguments_are_read() {
    accepts(
        "fn f() { var List list = List(items = [1, 2, 3, 4], length = 0); \
         list.push(list.length); list.push(list.len()); }",
    );
    rejects(
        "fn f() { var List list = List(items = [1, 2, 3, 4], length = 0); \
         list.push(grow(@list)); }",
        "cannot borrow `list` exclusively (`&mut`) while it is borrowed",
        &[
            "`list` is reserved here for `List.push`, which borrows it exclusively (`&mut`)",
            "so it can't be borrowed exclusively here: `grow` writes `list.length`",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_mut_argument_is_reserved_while_the_later_ones_are_read() {
    let add = "fn add(&mut List l, u32 v) { l.length += v; }\n";
    accepts(&format!(
        "{add}fn f(&mut List a) {{ var List list = List(items = [1, 2, 3, 4], length = 0); \
         add(@list, list.length); add(a, a.length); }}"
    ));
    // A `&mut` passed on is reserved too when a later argument is a call,
    // which copies it to a temporary first.
    let reads = "fn size(&List l) -> u32 { return l.length; }\n\
        fn peek(&mut List l) -> u32 { return l.length; }\n\
        fn reset(&mut List l) -> u32 { l.length = 0; return 0; }\n";
    accepts(&format!(
        "{add}{reads}fn f(&mut List a) {{ add(a, size(a)); }}"
    ));
    // A `&mut` is exclusive even if the callee only reads.
    rejects_newly(
        "mut_argument_while_reserved",
        &format!("{add}{reads}fn f(&mut List a) {{ add(a, peek(a)); }}"),
        "cannot borrow `a` exclusively (`&mut`) while it is borrowed",
        &[
            "`a` is reserved here for `add`, which borrows it exclusively (`&mut`)",
            "so it can't be borrowed exclusively here: `peek` reads `a.length`",
            USED_AGAIN,
        ],
    );
    rejects(
        &format!("{add}{reads}fn f(&mut List a) {{ add(a, reset(a)); }}"),
        "cannot borrow `a` exclusively (`&mut`) while it is borrowed",
        &[
            "`a` is reserved here for `add`, which borrows it exclusively (`&mut`)",
            "so it can't be borrowed exclusively here: `reset` writes `a.length`",
            USED_AGAIN,
        ],
    );
    let calls = "fn read(&mut Node a, &Node b) { a.value = b.value; }\n\
        fn put(&mut Node a, i32 v) { a.value = v; }\n\
        fn set(&mut Node a) -> i32 { a.value = 5; return 1; }\n";
    let main = |call: &str| format!("{calls}{}", main_with(call));
    // Two `&mut` arguments are both active at the call.
    rejects(
        &main("both(@n, @n);"),
        "cannot borrow `n` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`n` is passed exclusively (`&mut`) here",
            "`n` is also passed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here: `both` writes `n.value`",
        ],
    );
    // A shared argument is still live when the `&mut` one activates.
    rejects(
        &main("read(@n, @n);"),
        "cannot borrow `n` exclusively (`&mut`) while it is borrowed",
        &[
            "`n` is passed exclusively (`&mut`) here",
            "`n` is also passed here",
            "so it can't be borrowed exclusively here: `read` writes `n.value`",
        ],
    );
    // Overlapping arguments conflict even when the callee only reads them.
    let peeks = "fn peek(&mut Node a, &mut Node b) -> i32 { return a.value + b.value; }\n\
        fn peek_one(&mut Node a, &Node b) -> i32 { return a.value + b.value; }\n";
    rejects(
        &format!("{peeks}{}", main("peek(@n, @n);")),
        "cannot borrow `n` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`n` is passed exclusively (`&mut`) here",
            "`n` is also passed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here: `peek` reads `n.value`",
        ],
    );
    rejects(
        &format!("{peeks}{}", main("peek_one(@n, @n);")),
        "cannot borrow `n` exclusively (`&mut`) while it is borrowed",
        &[
            "`n` is passed exclusively (`&mut`) here",
            "`n` is also passed here",
            "so it can't be borrowed exclusively here: `peek_one` reads `n.value`",
        ],
    );
    rejects(
        &format!("{peeks}fn f(&mut Node m) {{ peek(m, m); }}"),
        "cannot borrow `m` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`m` is also passed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here: `peek` reads `m.value`",
        ],
    );
    // A later argument may not write the place while it is reserved.
    rejects(
        &main("put(@n, set(@n));"),
        "cannot borrow `n` exclusively (`&mut`) while it is borrowed",
        &[
            "`n` is reserved here for `put`, which borrows it exclusively (`&mut`)",
            "so it can't be borrowed exclusively here: `set` writes `n.value`",
            USED_AGAIN,
        ],
    );
}

// ── Places ─────────────────────────────────────────────────────────────────

#[test]
fn distinct_fields_are_disjoint() {
    accepts(
        "fn f() { var Rect r = Rect(width = 1, height = 2); \
         let &mut i32 w = @r.width; let &mut i32 h = @r.height; w = 3; h = 4; }",
    );
    rejects(
        "fn f() { var Rect r = Rect(width = 1, height = 2); \
         let &mut i32 w = @r.width; let &mut i32 v = @r.width; v = 3; w = 4; }",
        "cannot borrow `r.width` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`r.width` is borrowed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn nested_and_tuple_fields_are_disjoint() {
    accepts(
        "fn f(Outer o) { var Outer p = o; \
         let &mut i32 w = @p.a.width; let &mut i32 v = @p.b.width; w = 3; v = 4; \
         var (i32, (i32, i32)) t = (1, (2, 3)); \
         let &mut i32 t0 = @t.0; let &mut i32 t11 = @t.1.1; t0 = 1; t11 = 2; }",
    );
    rejects(
        "fn f(Outer o) { var Outer p = o; \
         let &mut Rect r = @p.a; let &mut i32 w = @p.a.width; w = 3; r.height = 4; }",
        "cannot borrow `p.a.width` exclusively (`&mut`) while `p.a` is already borrowed exclusively",
        &[
            "`p.a` is borrowed exclusively (`&mut`) here",
            "so `p.a.width` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn indexing_through_a_reference_borrows_only_the_array() {
    let s = "struct S { i32 left; [2]i32 right; }\n";
    accepts(&format!(
        "{s}fn f(&mut S s) -> i32 {{ let &i32 r = @s.left; s.right[0] = 1; return r; }}\n\
         fn g(&mut S s, &mut [3]i32 a) {{ s.right[0] = s.right[1]; a[0] = a[2]; a[1] += a[0]; }}"
    ));
    rejects(
        &format!(
            "{s}fn f(&mut S s, u32 i) -> i32 {{ let &i32 r = @s.right[i]; s.right[0] = 1; return r; }}"
        ),
        "cannot write `s.right[0]` while `s.right[_]` is borrowed",
        &[
            "`s.right[_]` is borrowed here",
            "so `s.right[0]` can't be written here",
            USED_AGAIN,
        ],
    );
    // Through the reference, constant indices are disjoint too.
    accepts(
        "fn f(&mut [3]i32 a) -> i32 { let &mut i32 m = @a[1]; let i32 v = a[0]; m = 2; return v; }",
    );
    rejects(
        "fn f(&mut [3]i32 a, u32 i) -> i32 { let &mut i32 m = @a[1]; let i32 v = a[i]; m = 2; \
         return v; }",
        "cannot read `a[_]` while `a[1]` is borrowed exclusively (`&mut`)",
        &[
            "`a[1]` is borrowed exclusively (`&mut`) here",
            "so `a[_]` can't be read here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn array_elements_are_one_place_unless_their_indices_are_constant() {
    rejects(
        &main_with("let &mut i32 p = @a[i]; let &mut i32 q = @a[j]; q = 1; p = 2;"),
        "cannot borrow `a[_]` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`a[_]` is borrowed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
    // Parallel assignment and multi-index assignment take no loans that
    // outlive them.
    accepts(&main_with("a[i], a[j] = a[j], a[i]; a[i, j] = 7;"));
}

#[test]
fn constant_indices_are_disjoint() {
    accepts(&main_with(
        "var &mut i32 p = @a[0]; var &mut i32 q = @a[1]; p += 1; q += 1; \
         let [2]&mut i32 both = [@a[0], @a[1]];",
    ));
    // Constant expressions and `let` constants fold, at any depth.
    accepts(&main_with(
        "let u32 k = 2; let &mut i32 p = @a[k]; let &mut i32 q = @a[k + 1]; \
         let &mut i32 r = @a[3 - 3]; p = 1; q = 2; r = 3; \
         var [2]Node ns = [Node(value = 1, other = 2), Node(value = 3, other = 4)]; \
         let &mut i32 s = @ns[0].value; let &mut i32 t = @ns[1].value; s = 1; t = 2; \
         var [2][3]i32 m = [[1, 2, 3], [4, 5, 6]]; \
         let &mut i32 u = @m[0][1]; let &mut i32 v = @m[0][2]; u = 1; v = 2;",
    ));
    rejects(
        &main_with("let &mut i32 p = @a[0]; let &mut i32 q = @a[0]; q = 1; p = 2;"),
        "cannot borrow `a[0]` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`a[0]` is borrowed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
    // An index known only at runtime may be any element.
    rejects(
        &main_with("let &mut i32 p = @a[i]; let &mut i32 q = @a[0]; q = 1; p = 2;"),
        "cannot borrow `a[0]` exclusively (`&mut`) while `a[_]` is already borrowed exclusively",
        &[
            "`a[_]` is borrowed exclusively (`&mut`) here",
            "so `a[0]` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
    rejects(
        &main_with("let &mut i32 p = @a[0]; a = [0 repeat 4]; p = 2;"),
        "cannot write `a` while `a[0]` is borrowed exclusively (`&mut`)",
        &[
            "`a[0]` is borrowed exclusively (`&mut`) here",
            "so `a` can't be written here",
            USED_AGAIN,
        ],
    );
    rejects(
        &main_with(
            "var [2][3]i32 m = [[1, 2, 3], [4, 5, 6]]; \
             let &mut i32 u = @m[0][1]; let &mut [3]i32 w = @m[0]; u = 1; w[2] = 2;",
        ),
        "cannot borrow `m[0]` exclusively (`&mut`) while `m[0][1]` is already borrowed exclusively",
        &[
            "`m[0][1]` is borrowed exclusively (`&mut`) here",
            "so `m[0]` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

// ── Control flow ──────────────────────────────────────────────────────────────

#[test]
fn borrows_are_tracked_across_branches() {
    accepts(&main_with(
        "let &mut i32 m = @x; if c { m = 1; } else { x = 2; }",
    ));
    rejects(
        &main_with("let &mut i32 m = @x; if c { x = 2; } m = 1;"),
        "cannot write `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be written here", USED_AGAIN],
    );
}

#[test]
fn a_loan_may_live_into_the_next_iteration() {
    // `prev` is set again before it is used: the old loan is dead.
    accepts(&main_with(
        "var &mut i32 prev = @y; var u32 k = 0; \
         while k < 2 { x = 1; prev = @x; prev = 2; k++; } prev = 3;",
    ));
    rejects(
        &main_with(
            "var &mut i32 prev = @y; var u32 k = 0; \
             while k < 2 { x = 1; prev = 3; prev = @x; k++; }",
        ),
        "cannot write `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be written here", USED_AGAIN],
    );
}

#[test]
fn break_and_continue_end_paths() {
    accepts(&main_with(
        "var u32 k = 0; while k < 3 { k++; let &mut i32 m = @x; continue if c; m = 1; } x = 5; \
         while true { let &mut i32 m = @x; break if c; m = 1; } x = 2;",
    ));
    rejects(
        &main_with("var &mut i32 m = @y; while true { m = @x; break if c; } x = 2; m = 3;"),
        "cannot write `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be written here", USED_AGAIN],
    );
}

#[test]
fn labeled_breaks_carry_loans_out_of_loops() {
    accepts(&main_with(
        "var &mut i32 m = @y; outer: while true { while true { m = @x; break outer; } } m = 2;",
    ));
    rejects(
        &main_with(
            "var &mut i32 m = @y; outer: while true { while true { m = @x; break outer; } } \
             x = 1; m = 2;",
        ),
        "cannot write `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be written here", USED_AGAIN],
    );
}

#[test]
fn a_loan_returned_on_one_path_does_not_block_the_other() {
    // Rust's current borrow checker rejects this ("NLL problem case #3").
    let lookup = "struct Map { [4]i32 values; u32 count; }\n\
        fn find(&Map m, u32 k) -> &i32 { return @m.values[k]; }\n\
        fn insert(&mut Map m, u32 k) { m.values[k] = 1; m.count += 1; }\n";
    accepts(&format!(
        "{lookup}fn get_or_insert(&mut Map m, u32 k) -> &i32 {{ \
         let &i32 v = find(m, k); if v > 0 {{ return v; }} \
         insert(m, k); return @m.values[k]; }}"
    ));
    rejects(
        &format!(
            "{lookup}fn get_or_insert(&mut Map m, u32 k) -> &i32 {{ \
             let &i32 v = find(m, k); if v > 0 {{ insert(m, k); return v; }} \
             return @m.values[k]; }}"
        ),
        "cannot borrow `m` exclusively (`&mut`) while `m.values[_]` is borrowed",
        &[
            "`m.values[_]` is borrowed here",
            "so `m` can't be borrowed exclusively here: `insert` writes `m.values[_]`",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_branch_that_cannot_run_keeps_no_loan() {
    accepts(&main_with(
        "let &mut i32 m = @x; x = 2; if false { m = 3; }",
    ));
    rejects(
        &main_with("let &mut i32 m = @x; x = 2; if c { m = 3; }"),
        "cannot write `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be written here", USED_AGAIN],
    );
}

#[test]
fn a_multi_index_assignment_may_read_its_array() {
    accepts(&main_with("a[0, 1] = a[2]; a[a[3] - 4, 2] = a[0];"));
    accepts("fn f(&mut [3]i32 a) { a[0, 1] = a[2]; }");
    rejects(
        &main_with("let &i32 r = @a[2]; a[0, 1] = 5; x = r;"),
        "cannot borrow `a` exclusively (`&mut`) while `a[2]` is borrowed",
        &[
            "`a[2]` is borrowed here",
            "so `a` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_multi_index_assignment_holds_its_array_until_it_writes() {
    // The value may not rebind the elements being written: the targets are
    // located first, through a reference to `refs` that lives until the
    // writes.
    accepts(
        "fn f() { var i32 p = 1; var i32 q = 2; var [2]&mut i32 refs = [@p, @q]; \
         refs[0, 1] = 5; }",
    );
    rejects(
        "fn rebind(&mut [2]&mut i32 refs, &mut i32 c) -> i32 { refs[0] = c; return 5; }\n\
         fn f() { var i32 p = 1; var i32 q = 2; var i32 r = 3; \
         var [2]&mut i32 refs = [@p, @q]; refs[0, 1] = rebind(@refs, @r); }",
        "cannot borrow `refs` exclusively (`&mut`) while it is borrowed",
        &[
            "`refs` is borrowed here",
            "so it can't be borrowed exclusively here: `rebind` writes `refs[_]`",
            USED_AGAIN,
        ],
    );
}

// ── Calls ─────────────────────────────────────────────────────────────────────

#[test]
fn a_returned_reference_keeps_its_arguments_borrowed() {
    accepts(
        "fn f() -> i32 { var [2]i32 arr = [1, 2]; let &i32 r = first_of(@arr); \
         let i32 v = r; arr[1] = 5; return v; }",
    );
    rejects(
        "fn f() -> i32 { var [2]i32 arr = [1, 2]; let &i32 r = first_of(@arr); \
         arr[1] = 5; return r; }",
        "cannot write `arr[1]` while `arr[_]` is borrowed",
        &[
            "`arr[_]` is borrowed here",
            "so `arr[1]` can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_mut_argument_may_receive_the_other_arguments() {
    accepts(
        "fn f() -> i32 { var i32 x = 1; let i32 z = 2; var C c = C(cur = @z); \
         store(@c, @x); let i32 v = c.cur; x = 5; return v; }",
    );
    rejects(
        "fn f() -> i32 { var i32 x = 1; let i32 z = 2; var C c = C(cur = @z); \
         store(@c, @x); x = 5; return c.cur; }",
        "cannot write `x` while it is borrowed",
        &[
            "`x` is borrowed here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_returned_view_keeps_its_arguments_borrowed() {
    accepts(
        "fn f() -> i32 { var i32 x = 1; let V v = wrap_v(@x); let i32 r = v.r; x = 2; return r; }",
    );
    rejects(
        "fn f() -> i32 { var i32 x = 1; let V v = wrap_v(@x); x = 2; return v.r; }",
        "cannot write `x` while it is borrowed",
        &[
            "`x` is borrowed here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_parameter_target_may_not_refer_into_itself() {
    accepts("struct S { &i32 r; i32 v; }\nfn link(&mut S s, &i32 o) { s.r = o; }");
    rejects(
        "struct S { &i32 r; i32 v; }\nfn link(&mut S s) { s.r = @s.v; }",
        "cannot store a reference into what parameter `s` refers to in that same place",
        &[],
    );
}

#[test]
fn a_call_may_not_store_into_its_argument_a_reference_into_it() {
    let set = "struct S { &i32 r; i32 v; }\n\
        fn set(&mut S d, &i32 r) { d.r = r; }\n\
        fn set_ref(&mut &i32 dst, &i32 src) { dst = src; }\n";
    accepts(&format!(
        "{set}fn link(&mut S s, &i32 o) {{ set(s, o); set_ref(@s.r, o); }}"
    ));
    rejects(
        &format!("{set}fn link(&mut S s) {{ set_ref(@s.r, @s.v); }}"),
        "cannot store a reference into what parameter `s` refers to in that same place",
        &[],
    );
    // Passing all of `s` with a part of it is already an overlap.
    rejects(
        &format!("{set}fn link(&mut S s) {{ set(s, @s.v); }}"),
        "cannot borrow `s` exclusively (`&mut`) while `s.v` is borrowed",
        &[
            "`s` is passed exclusively (`&mut`) here",
            "`s.v` is also passed here",
            "so `s` can't be borrowed exclusively here",
        ],
    );
}

// ── Inferred summaries ────────────────────────────────────────────────────────

/// Functions whose summaries the cases rely on: each one's summary is
/// inferred from its body.
const SUMMARIES: &str = "struct Item { i32 v; }\n\
    struct Bag { [2]Item items; u32 count; }\n\
    struct Cell { &mut i32 r; i32 n; }\n\
    fn pick(&i32 a, &i32 b) -> &i32 { return a; }\n\
    fn pick_n(&i32 a, &i32 b, u32 n) -> &i32 { if n == 0 { return a; } return pick_n(a, b, n - 1); }\n\
    fn ping(&i32 a, &i32 b, u32 n) -> &i32 { if n == 0 { return a; } return pong(a, b, n - 1); }\n\
    fn pong(&i32 a, &i32 b, u32 n) -> &i32 { return ping(a, b, n); }\n\
    fn swap_ping(&i32 a, &i32 b, u32 n) -> &i32 { if n == 0 { return a; } return swap_pong(a, b, n - 1); }\n\
    fn swap_pong(&i32 a, &i32 b, u32 n) -> &i32 { return swap_ping(b, a, n); }\n\
    fn keep(&mut C c, &i32 a, &i32 b) { c.cur = a; }\n\
    fn keep_n(&mut C c, &i32 a, &i32 b, u32 n) { if n == 0 { c.cur = a; return; } keep_n(c, a, b, n - 1); }\n\
    fn keep_swap(&mut C c, &i32 a, &i32 b, u32 n) { if n == 0 { c.cur = a; return; } keep_swap(c, b, a, n - 1); }\n\
    fn set_count(&mut Bag b) { b.count = 1; }\n\
    impl Bag {\n\
        fn bump_count(&mut self) { self.count += 1; }\n\
        fn add(&mut self) { self.items[0] = Item(v = 1); }\n\
        fn first(&mut self) -> i32 { return self.items[0].v; }\n\
        fn read_count(&mut self) -> u32 { return self.count; }\n\
        fn bump_n(&mut self, u32 n) { if n > 0 { self.bump_n(n - 1); } self.count += 1; }\n\
        fn even_count(&mut self, u32 n) { if n > 0 { self.odd_count(n - 1); } }\n\
        fn odd_count(&mut self, u32 n) { if n > 0 { self.even_count(n - 1); } else { self.count = 0; } }\n\
        fn even(&mut self, u32 n) { if n > 0 { self.odd(n - 1); } }\n\
        fn odd(&mut self, u32 n) { if n > 0 { self.even(n - 1); } else { self.items[0] = Item(v = 0); } }\n\
        fn through(&mut self) { var &mut Bag other = self; other.count = 2; }\n\
    }\n\
    struct Holder { &mut Bag b; }\n\
    impl Bag { fn wrap(&mut self) { var Holder h = Holder(b = self); h.b.count = 2; } }\n\
    impl Cell {\n\
        fn poke(&mut self) { self.r = 5; }\n\
        fn bump(&mut self) { self.n += 1; }\n\
    }\n";

/// `body` as a function walking `b.items` while it calls `call` on `b`.
fn walk(call: &str) -> String {
    format!("{SUMMARIES}fn walk(&mut Bag b) {{ for Item it in b.items {{ {call}; }} }}")
}

/// `body` after `x` and `y`, using the reference `r` it makes last.
fn with_xy(body: &str) -> String {
    format!(
        "{SUMMARIES}fn main() -> i32 {{ var i32 x = 1; var i32 y = 2; var i32 z = 0; \
         var C c = C(cur = @z); {body} }}"
    )
}

/// The labels of writing `x` while a call's result or store keeps it.
const X_BORROWED: [&str; 3] = [
    "`x` is borrowed here",
    "so it can't be written here",
    USED_AGAIN,
];

#[test]
fn a_returned_reference_keeps_only_what_it_comes_from_borrowed() {
    accepts(&with_xy("let &i32 r = pick(@x, @y); y = 3; return r;"));
    rejects(
        &with_xy("let &i32 r = pick(@x, @y); x = 3; return r;"),
        "cannot write `x` while it is borrowed",
        &X_BORROWED,
    );
}

#[test]
fn a_recursive_function_returns_from_what_its_recursion_does() {
    accepts(&with_xy("let &i32 r = pick_n(@x, @y, 3); y = 3; return r;"));
    rejects(
        &with_xy("let &i32 r = pick_n(@x, @y, 3); x = 3; return r;"),
        "cannot write `x` while it is borrowed",
        &X_BORROWED,
    );
    // Mutual recursion: `pong` passes its arguments on in order...
    accepts(&with_xy("let &i32 r = ping(@x, @y, 3); y = 3; return r;"));
    // ...while `swap_pong` swaps them, so either may be returned.
    rejects(
        &with_xy("let &i32 r = swap_ping(@x, @y, 3); y = 3; return r;"),
        "cannot write `y` while it is borrowed",
        &[
            "`y` is borrowed here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_mut_argument_receives_only_what_is_stored_in_it() {
    accepts(&with_xy("keep(@c, @x, @y); y = 3; return c.cur;"));
    rejects(
        &with_xy("keep(@c, @x, @y); x = 3; return c.cur;"),
        "cannot write `x` while it is borrowed",
        &X_BORROWED,
    );
    accepts(&with_xy("keep_n(@c, @x, @y, 2); y = 3; return c.cur;"));
    rejects(
        &with_xy("keep_swap(@c, @x, @y, 2); y = 3; return c.cur;"),
        "cannot write `y` while it is borrowed",
        &[
            "`y` is borrowed here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_method_conflicts_only_with_the_fields_it_writes() {
    accepts(&walk("b.bump_count()"));
    rejects(
        &walk("b.add()"),
        "cannot borrow `b` exclusively (`&mut`) while `b.items` is borrowed",
        &[
            "`b.items` is borrowed here, for the whole loop",
            "so `b` can't be borrowed exclusively here: `Bag.add` writes `b.items[_]`",
        ],
    );
}

#[test]
fn a_mut_argument_is_exclusive_over_what_the_callee_reads() {
    let peeks = "fn peek(&mut Node a) -> i32 { return a.value; }\n\
        fn peek_other(&mut Node a) -> i32 { return a.other; }\n\
        fn use_i(i32 v) {}\n";
    rejects_newly(
        "mut_argument_beside_a_shared_loan",
        &format!(
            "{peeks}{}",
            main_with("let &Node s = @n; let i32 k = peek(@n); let Node t = s;")
        ),
        "cannot borrow `n` exclusively (`&mut`) while it is borrowed",
        &[
            "`n` is borrowed here",
            "so it can't be borrowed exclusively here: `peek` reads `n.value`",
            USED_AGAIN,
        ],
    );
    // A part the callee never touches is not part of the `&mut`.
    accepts(&format!(
        "{peeks}{}",
        main_with("let &i32 s = @n.value; let i32 k = peek_other(@n); use_i(s);")
    ));
    let methods = "impl Bag {\n\
        fn count_mut(&mut self) -> u32 { return self.count; }\n\
        fn first_mut(&mut self) -> i32 { return self.items[0].v; }\n\
        }\n";
    let walk = |call: &str| {
        format!(
            "{SUMMARIES}{methods}fn walk(&mut Bag b) {{ for Item it in b.items {{ {call}; }} }}"
        )
    };
    accepts(&walk("let u32 c = b.count_mut()"));
    rejects_newly(
        "mut_method_reading_the_walked_array",
        &walk("let i32 c = b.first_mut()"),
        "cannot borrow `b` exclusively (`&mut`) while `b.items` is borrowed",
        &[
            "`b.items` is borrowed here, for the whole loop",
            "so `b` can't be borrowed exclusively here: `Bag.first_mut` reads `b.items[_].v`",
        ],
    );
}

#[test]
fn a_method_conflicts_only_with_the_fields_it_reads() {
    let main = |call: &str| {
        format!(
            "{SUMMARIES}fn main() -> u32 {{ var Bag b = Bag(items = [Item(v = 1), Item(v = 2)], \
             count = 0); let &mut u32 n = @b.count; let i32 k = {call}; n = 1; return 0; }}"
        )
    };
    accepts(&main("b.first()"));
    rejects(
        &main("i32.checked(b.read_count())"),
        "cannot borrow `b` exclusively (`&mut`) while `b.count` is already borrowed exclusively",
        &[
            "`b.count` is borrowed exclusively (`&mut`) here",
            "so `b` can't be borrowed exclusively here: `Bag.read_count` reads `b.count`",
            USED_AGAIN,
        ],
    );
}

/// A bag whose items are a `List`, with callees reading only `count` and
/// callees reading `items` too.
const BAG: &str = "struct Bag { List items; u32 count; }\n\
    impl Bag {\n\
        fn count_value(&self) -> u32 { return self.count; }\n\
        fn total(&self) -> u32 { return self.count + self.items.length; }\n\
    }\n\
    fn read_count(&Bag b) -> u32 { return b.count; }\n\
    fn read_all(&Bag b) -> u32 { return b.count + b.items.length; }\n\
    fn pass_on(&Bag b) -> u32 { let &Bag c = b; return read_count(c); }\n";

/// `call` made while `@b.items` is held, with `b` a local and with `b` a
/// `&mut Bag` parameter.
fn with_items(call: &str) -> [String; 2] {
    let body =
        format!("var &mut List items = @b.items; let u32 n = {call}; items.push(n); return n;");
    [
        format!(
            "{BAG}fn f() -> u32 {{ var Bag b = Bag(items = List(items = [1, 2, 3, 4], \
             length = 0), count = 0); {body} }}"
        ),
        format!("{BAG}fn f(&mut Bag b) -> u32 {{ {body} }}"),
    ]
}

#[test]
fn a_shared_argument_conflicts_only_with_the_fields_the_callee_reads() {
    let [local, param] = with_items("b.count_value()");
    accepts(&local);
    accepts(&param);
    accepts(&with_items("read_count(@b)")[0]);
    // A `&mut` passed to a `&T` parameter, and a `&T` passed on.
    accepts(&with_items("read_count(b)")[1]);
    accepts(&with_items("pass_on(b)")[1]);
    let reads_items = |src: &str, callee: &str| {
        rejects(
            src,
            "cannot borrow `b` while `b.items` is borrowed exclusively (`&mut`)",
            &[
                "`b.items` is borrowed exclusively (`&mut`) here",
                &format!("so `b` can't be borrowed here: `{callee}` reads `b.items.length`"),
                USED_AGAIN,
            ],
        );
    };
    let [local, param] = with_items("b.total()");
    reads_items(&local, "Bag.total");
    reads_items(&param, "Bag.total");
    reads_items(&with_items("read_all(@b)")[0], "read_all");
    reads_items(&with_items("read_all(b)")[1], "read_all");
}

#[test]
fn a_callee_returning_the_address_of_a_field_touches_that_field() {
    // Taking `@b.items` counts as reading `b.items`, even if its value is
    // never read: the result may point there, so the call conflicts with
    // the live `items` alias written while the result is held.
    let callees = "fn items_ref(&Bag b) -> &List { return @b.items; }\n\
        fn first_item(&Bag b) -> &u32 { return @b.items.items[0]; }\n";
    let cases = [
        ("items_ref", "&List", "n.length", "`b.items`"),
        ("first_item", "&u32", "n", "`b.items.items[_]`"), // summaries keep `[_]`
    ];
    for (callee, ty, value, part) in cases {
        let body = format!(
            "var &mut List items = @b.items; let {ty} n = {callee}(b_arg); \
             items.length = 2; return {value};"
        );
        let local = format!(
            "{BAG}{callees}fn f() -> u32 {{ var Bag b = Bag(items = List(items = [1, 2, 3, 4], \
             length = 0), count = 0); {} }}",
            body.replace("b_arg", "@b")
        );
        let param = format!(
            "{BAG}{callees}fn f(&mut Bag b) -> u32 {{ {} }}",
            body.replace("b_arg", "b")
        );
        for src in [local, param] {
            rejects(
                &src,
                "cannot borrow `b` while `b.items` is borrowed exclusively (`&mut`)",
                &[
                    "`b.items` is borrowed exclusively (`&mut`) here",
                    &format!("so `b` can't be borrowed here: `{callee}` reads {part}"),
                    USED_AGAIN,
                ],
            );
        }
    }
}

#[test]
fn a_callee_without_a_body_reads_all_of_its_shared_arguments() {
    // `read_count` without its body: only its signature is known.
    let [src, _] = with_items("read_count(@b)");
    let full = built(&src);
    let mut program = MirProgram::new();
    program.set_structs(full.structs().clone());
    for decl in full.decls().iter() {
        program.declare(decl.clone());
    }
    for body in full.bodies() {
        if full.fn_name(body.def_id()) != "read_count" {
            program.set_body(body.clone()).expect("declared");
        }
    }
    let errors = analyze_program(&mut program, &TARGET).expect_err("expected an error");
    let error = &errors.0[0];
    assert_eq!(
        error.kind.to_string(),
        "cannot borrow `b` while `b.items` is borrowed exclusively (`&mut`)"
    );
    let labels: Vec<&str> = error
        .labels
        .iter()
        .map(|label| label.message.as_str())
        .collect();
    assert_eq!(
        labels,
        [
            "`b.items` is borrowed exclusively (`&mut`) here",
            "so `b` can't be borrowed here",
            USED_AGAIN,
        ]
    );
}

// ── Results that point into part of an argument ──────────────────────────────

/// Callees returning references into one part of what they are given, in
/// each way a reference can be made.
const RESULTS: &str = "struct Bag { [4]u32 items; u32 count; }\n\
    impl Bag {\n\
        fn count_ref(&self) -> &u32 { return @self.count; }\n\
        fn items_ref(&self) -> &[4]u32 { return @self.items; }\n\
        fn first_ref(&self) -> &u32 { return @self.items[0]; }\n\
        fn items_alias(&self) -> &[4]u32 { let &[4]u32 r = @self.items; return r; }\n\
        fn self_alias(&self) -> &u32 { let &Bag s = self; return @s.count; }\n\
        fn items_nested(&self) -> &[4]u32 { return self.items_ref(); }\n\
        fn either(&self, bool c) -> &u32 { if c { return @self.count; } return @self.items[1]; }\n\
        fn last(&self) -> &u32 { var &u32 r = @self.count; var u32 i = 0; while i < 4 { r = @self.items[i]; i++; } return r; }\n\
    }\n\
    struct Holder { &[4]u32 r; u32 k; }\n\
    fn hold(&Bag b) -> Holder { return Holder(r = @b.items, k = 1); }\n\
    fn deep(&Bag b, u32 n) -> &u32 { if n == 0 { return @b.count; } return deep(b, n - 1); }\n\
    fn even(&Bag b, u32 n) -> &u32 { if n == 0 { return @b.count; } return odd(b, n - 1); }\n\
    fn odd(&Bag b, u32 n) -> &u32 { if n == 0 { return @b.count; } return even(b, n - 1); }\n\
    fn deep_items(&Bag b, u32 n) -> &u32 { if n == 0 { return @b.items[0]; } return deep_items(b, n - 1); }\n\
    struct A { u32 x; u32 other; }\n\
    struct Two { &mut u32 x; &mut u32 y; }\n\
    fn two(&mut A a, &mut A b) -> Two { return Two(x = @a.x, y = @b.x); }\n\
    struct H { &i32 r; i32 k; }\n\
    fn get(&H h) -> &i32 { return h.r; }\n";

/// `body` in a function given `b`, then `use`d: the result `r` it makes
/// is used last.
fn with_result(body: &str, ty: &str) -> String {
    format!(
        "{RESULTS}fn use_it({ty} r) {{}}\n\
         fn f(&mut Bag b, [4]u32 other) {{ {body} use_it(r); }}"
    )
}

/// The labels of writing `place` while a result points into it.
fn result_borrowed(place: &str) -> [String; 3] {
    [
        format!("`{place}` is borrowed here"),
        "so it can't be written here".to_string(),
        USED_AGAIN.to_string(),
    ]
}

/// Asserts that `src` writes `place` while a result points into it.
fn rejects_result(src: &str, place: &str) {
    let labels = result_borrowed(place);
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    rejects(
        src,
        &format!("cannot write `{place}` while it is borrowed"),
        &labels,
    );
}

/// Asserts that `src` writes `b.items` while a result points into one of
/// its elements.
fn rejects_element_result(src: &str) {
    rejects(
        src,
        "cannot write `b.items` while `b.items[_]` is borrowed",
        &[
            "`b.items[_]` is borrowed here",
            "so `b.items` can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_result_borrows_only_the_part_it_points_into() {
    accepts_newly(
        "count_result_then_items_written",
        &with_result("let &u32 r = b.count_ref(); b.items = other;", "&u32"),
    );
    rejects_result(
        &with_result("let &u32 r = b.count_ref(); b.count = 5;", "&u32"),
        "b.count",
    );
}

#[test]
fn every_way_to_make_a_reference_touches_its_part() {
    // Each callee returns a reference into `b.items`: writing it while the
    // result is used is an error, writing `b.count` is not.
    let whole = [
        ("b.items_ref()", "address_result"),   // `@` with no read
        ("b.items_alias()", "alias_result"),   // a local alias
        ("b.items_nested()", "nested_result"), // a nested call
    ];
    for (call, name) in whole {
        let body = |write: &str| format!("let &[4]u32 r = {call}; {write}");
        rejects_result(
            &with_result(&body("b.items = other;"), "&[4]u32"),
            "b.items",
        );
        accepts_newly(name, &with_result(&body("b.count = 5;"), "&[4]u32"));
    }
    let elements = [
        ("b.first_ref()", "element_result"),      // `@b.items[0]`
        ("deep_items(b, 3)", "recursive_result"), // recursion
    ];
    for (call, name) in elements {
        let body = |write: &str| format!("let &u32 r = {call}; {write}");
        rejects_element_result(&with_result(&body("b.items = other;"), "&u32"));
        accepts_newly(name, &with_result(&body("b.count = 5;"), "&u32"));
    }
    // A struct field holding a reference.
    let held = |write: &str| format!("let Holder h = hold(b); {write} let &[4]u32 r = h.r;");
    rejects_result(
        &with_result(&held("b.items = other;"), "&[4]u32"),
        "b.items",
    );
    accepts_newly(
        "struct_field_result",
        &with_result(&held("b.count = 5;"), "&[4]u32"),
    );
    // Two return paths, and a loop: either part may be returned.
    for call in ["b.either(true)", "b.last()"] {
        let body = |write: &str| format!("let &u32 r = {call}; {write}");
        rejects_element_result(&with_result(&body("b.items = other;"), "&u32"));
        rejects_result(&with_result(&body("b.count = 5;"), "&u32"), "b.count");
    }
    // A copy of the parameter: what is borrowed through it is its part.
    let copied = |write: &str| format!("let &u32 r = b.self_alias(); {write}");
    rejects_result(&with_result(&copied("b.count = 5;"), "&u32"), "b.count");
    accepts_newly(
        "parameter_copy_result",
        &with_result(&copied("b.items = other;"), "&u32"),
    );
}

#[test]
fn a_recursive_result_borrows_the_part_its_recursion_does() {
    accepts_newly(
        "recursive_count_result",
        &with_result("let &u32 r = deep(b, 3); b.items = other;", "&u32"),
    );
    rejects_result(
        &with_result("let &u32 r = deep(b, 3); b.count = 5;", "&u32"),
        "b.count",
    );
    accepts_newly(
        "mutually_recursive_count_result",
        &with_result("let &u32 r = even(b, 3); b.items = other;", "&u32"),
    );
    rejects_result(
        &with_result("let &u32 r = odd(b, 3); b.count = 5;", "&u32"),
        "b.count",
    );
}

#[test]
fn a_view_built_from_two_parameters_borrows_one_part_of_each() {
    let main = |body: &str| {
        format!(
            "{RESULTS}fn use_two(Two t) {{}}\n\
             fn main() {{ var A a = A(x = 1, other = 2); var A b = A(x = 3, other = 4); \
             let Two t = two(@a, @b); {body} use_two(t); }}"
        )
    };
    accepts_newly("view_of_two_parameters", &main("a.other = 5; b.other = 6;"));
    for place in ["a.x", "b.x"] {
        rejects(
            &main(&format!("{place} = 6;")),
            &format!("cannot write `{place}` while it is borrowed exclusively (`&mut`)"),
            &[
                &format!("`{place}` is borrowed exclusively (`&mut`) here"),
                "so it can't be written here",
                USED_AGAIN,
            ],
        );
    }
}

#[test]
fn a_result_loaded_through_a_reference_field_borrows_what_the_field_does() {
    let main = |body: &str| {
        format!(
            "{RESULTS}fn use_ref(&i32 r) {{}}\n\
             fn main() {{ var i32 x = 1; var H h = H(r = @x, k = 1); let &i32 g = get(@h); \
             {body} use_ref(g); }}"
        )
    };
    accepts_newly("result_loaded_from_a_field", &main("h.k = 2;"));
    // The result is a copy of the field: replacing the field leaves it as
    // it is, writing what it points to does not.
    accepts_newly("field_replaced_after_a_copy_of_it", &main("h.r = @x;"));
    rejects_result(&main("x = 2;"), "x");
}

/// `src` with the body of `function` left out: only its signature is known.
fn without_body(src: &str, function: &str) -> MirProgram {
    let full = built(src);
    let mut program = MirProgram::new();
    program.set_structs(full.structs().clone());
    for decl in full.decls().iter() {
        program.declare(decl.clone());
    }
    for body in full.bodies() {
        if full.fn_name(body.def_id()) != function {
            program.set_body(body.clone()).expect("declared");
        }
    }
    program
}

#[test]
fn a_callee_without_a_body_returns_into_all_of_its_argument() {
    // `count_ref` without its body: only its signature is known.
    let src = with_result("let &u32 r = b.count_ref(); b.items = other;", "&u32");
    let mut program = without_body(&src, "Bag.count_ref");
    let errors = analyze_program(&mut program, &TARGET).expect_err("expected an error");
    let error = &errors.0[0];
    assert_eq!(
        error.kind.to_string(),
        "cannot write `b.items` while `b` is borrowed"
    );
    let labels: Vec<&str> = error
        .labels
        .iter()
        .map(|label| label.message.as_str())
        .collect();
    assert_eq!(
        labels,
        [
            "`b` is borrowed here",
            "so `b.items` can't be written here",
            USED_AGAIN,
        ]
    );
}

#[test]
fn recursive_methods_use_the_fields_their_recursion_does() {
    accepts(&walk("b.bump_n(3)"));
    accepts(&walk("b.even_count(3)"));
    rejects(
        &walk("b.even(3)"),
        "cannot borrow `b` exclusively (`&mut`) while `b.items` is borrowed",
        &[
            "`b.items` is borrowed here, for the whole loop",
            "so `b` can't be borrowed exclusively here: `Bag.even` writes `b.items[_]`",
        ],
    );
}

#[test]
fn a_copy_of_self_is_followed_until_it_escapes() {
    // `other` only ever holds `self`: what it writes, `through` writes.
    accepts(&walk("b.through()"));
    // Stored in a struct, the copy may do anything with all of `b`.
    rejects(
        &walk("b.wrap()"),
        "cannot borrow `b` exclusively (`&mut`) while `b.items` is borrowed",
        &[
            "`b.items` is borrowed here, for the whole loop",
            "so `b` can't be borrowed exclusively here",
        ],
    );
}

#[test]
fn a_mut_argument_is_narrowed_whether_passed_on_or_borrowed() {
    // `b` is reborrowed by the call itself, `@v` reserved until it.
    accepts(&walk("set_count(b)"));
    let main = |call: &str| {
        format!(
            "{SUMMARIES}fn clear(&mut Bag b) {{ b.items[0] = Item(v = 0); }}\n\
             fn main() -> u8 {{ var Bag v = Bag(items = [Item(v = 1), Item(v = 2)], \
             count = 0); for Item it in v.items {{ {call}; }} return 0; }}"
        )
    };
    accepts(&main("set_count(@v)"));
    rejects(
        &main("clear(@v)"),
        "cannot borrow `v` exclusively (`&mut`) while `v.items` is borrowed",
        &[
            "`v.items` is borrowed here, for the whole loop",
            "so `v` can't be borrowed exclusively here: `clear` writes `v.items[_]`",
        ],
    );
}

#[test]
fn a_returned_mut_reference_uses_its_argument_whole() {
    let id = "fn id(&mut Node v) -> &mut Node { return v; }\n\
        impl Node { fn set(&mut self) { let &mut Node r = id(self); r.value = 5; } }\n";
    accepts(&format!(
        "{id}fn f(&mut Node n) {{ let &mut Node m = id(n); m.value = 1; n.value = 2; }}"
    ));
    rejects(
        &format!(
            "{id}fn f(&mut Node n) -> i32 {{ let &i32 s = @n.other; let &mut Node m = id(n); m.value = 5; return s; }}"
        ),
        "cannot borrow `n` exclusively (`&mut`) while `n.other` is borrowed",
        &[
            "`n.other` is borrowed here",
            "so `n` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
    // Through a method that writes through what `id` returns.
    rejects(
        &format!("{id}fn f(&mut Node n) -> i32 {{ let &i32 s = @n.value; n.set(); return s; }}"),
        "cannot borrow `n` exclusively (`&mut`) while `n.value` is borrowed",
        &[
            "`n.value` is borrowed here",
            "so `n` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_copy_of_a_reference_whose_address_is_taken_is_not_followed() {
    rejects(
        "fn write(&mut i32 v) { var &mut i32 p = v; let &mut &mut i32 q = @p; q = 2; }\n\
         fn f(&mut i32 v) -> i32 { let &i32 s = v; write(v); return s; }",
        "cannot borrow `v` exclusively (`&mut`) while it is borrowed",
        &[
            "`v` is borrowed here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_narrowed_argument_is_itself_only_read() {
    accepts(
        "fn set_other(&mut Node n) { n.other = 1; }\n\
         fn f(&mut Node n) -> i32 { let &mut i32 v = @n.value; set_other(n); v = 3; return v; }",
    );
    rejects(
        "fn set_value(&mut Node n) { n.value = 1; }\n\
         fn f(&mut Node n) -> i32 { let &mut i32 v = @n.value; set_value(n); v = 3; return v; }",
        "cannot borrow `n` exclusively (`&mut`) while `n.value` is already borrowed exclusively",
        &[
            "`n.value` is borrowed exclusively (`&mut`) here",
            "so `n` can't be borrowed exclusively here: `set_value` writes `n.value`",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_method_writing_through_a_reference_field_uses_that_field() {
    let main = |call: &str| {
        format!(
            "{SUMMARIES}fn main() -> i32 {{ var i32 x = 1; var Cell w = Cell(r = @x, n = 0); \
             let &i32 seen = w.r; {call}; return seen; }}"
        )
    };
    accepts(&main("w.bump()"));
    rejects(
        &main("w.poke()"),
        "cannot borrow `w` exclusively (`&mut`) while `w.r` is borrowed",
        &[
            "`w.r` is borrowed here",
            "so `w` can't be borrowed exclusively here: `Cell.poke` writes `w.r`",
            USED_AGAIN,
        ],
    );
}

// ── Storage ───────────────────────────────────────────────────────────────────

#[test]
fn a_reference_may_not_outlive_its_block() {
    accepts(&main_with(
        "if c { let i32 inner = 3; let &i32 r = @inner; x = r; }",
    ));
    rejects(
        &main_with("var &i32 r = @x; if c { let i32 inner = 3; r = @inner; } y = r;"),
        "a reference to `inner` is used after its block ends; declare `inner` outside the block to keep it",
        &[
            "`inner` is borrowed here",
            "`inner` ends with this block",
            "but the reference is used again here",
        ],
    );
}

#[test]
fn a_loop_variable_ends_with_its_iteration() {
    rejects(
        &main_with("var &i32 r = @x; for v in a { r = @v; } y = r;"),
        "a reference to `v` is used after its block ends; declare `v` outside the block to keep it",
        &[
            "`v` is borrowed here",
            "`v` ends with this block",
            "but the reference is used again here",
        ],
    );
}

/// The errors for `src`, in the default mode.
fn errors(src: &str) -> Vec<String> {
    let errors = analyze_program(&mut built(src), &TARGET).expect_err(src);
    errors.0.iter().map(|e| e.kind.to_string()).collect()
}

/// The next iteration makes the local anew: that is no write of it, and
/// the only mistake is the reference kept past the end of this one.
#[test]
fn a_reference_kept_into_the_next_iteration_is_one_error() {
    let ends = "a reference to `l` is used after its block ends; declare `l` outside the block \
                to keep it";
    rejects(
        &main_with("var &i32 r = @x; while c { var i32 l = 1; if r == 1 { } r = @l; }"),
        ends,
        &[
            "`l` is borrowed here",
            "`l` ends with this block",
            "but the reference is used again here",
        ],
    );
    for body in [
        "var &i32 r = @x; while c { var i32 l = 1; if r == 1 { } r = @l; }",
        "var &i32 r = @x; repeat 3 { let i32 l = r; r = @l; }",
        "var &i32 r = @x; while c { var i32 l = 1; l += 1; y = r; if y > 3 { continue; } r = @l; }",
        "var &i32 r = @x; while c { while c { var i32 l = 1; y = r; r = @l; } }",
        "var Node o = n; var &i32 r = @x; while c { var Node l = o; l.other = 3; y = r; \
         r = @l.other; }",
    ] {
        assert_eq!(errors(&main_with(body)), [ends], "{body}");
    }
    // Two mistakes are still two errors: `l` is also written while this
    // iteration's reference to it is in use.
    let two = "var &i32 r = @x; while c { var i32 l = 1; y = r; r = @l; l = 2; y = r; }";
    assert_eq!(
        errors(&main_with(two)),
        [ends, "cannot write `l` while it is borrowed"]
    );
    // A variable outside the loop is written while borrowed.
    let outside = "var i32 l = 0; var &i32 r = @x; while c { l = 1; y = r; r = @l; }";
    assert_eq!(
        errors(&main_with(outside)),
        ["cannot write `l` while it is borrowed"]
    );
}

#[test]
fn a_returned_reference_to_a_local_points_at_the_return() {
    let src = "fn f() -> &i32\n{\n    let i32 x = 1;\n    let &i32 r = @x;\n    return r;\n}";
    rejects(
        src,
        "cannot return a reference to `x`: it is a local variable and ends with the function; \
         return its value instead",
        &["`x` is borrowed here", "and returned here"],
    );
    // The error is at the return, the borrow on its own line.
    let full = format!("{PRELUDE}{src}");
    let text = |span: xenonc::source::Span| &full[span.start..span.end];
    let error = first_error(src);
    assert_eq!(text(error.span), "return r;");
    assert_eq!(text(error.labels[0].span), "@x");
    assert_eq!(text(error.labels[1].span), "return r;");
}

// ── `for` over an array ────────────────────────────────────────────────────────

#[test]
fn a_for_loop_borrows_its_array() {
    accepts(&main_with(
        "for v in a { x += v; } for u32 k in 0 until 4 { a[k] = 0; }",
    ));
    rejects(
        &main_with("for v in a { a[0] = v; }"),
        "cannot write `a[0]` while `a` is borrowed",
        &[
            "`a` is borrowed here, for the whole loop",
            "so `a[0]` can't be written here",
        ],
    );
    // The borrow ends at the last element read.
    accepts(&main_with(
        "for v in a { a[0] = v; break; } for _ in a { a[0] = 0; }",
    ));
}

// ── Raw pointers ──────────────────────────────────────────────────────────────

#[test]
fn raw_pointers_alias_freely() {
    accepts(&main_with(
        "let *mut i32 p = @x; let *mut i32 q = @x; *p = 2; *q = 3; x = 4; *p = 5; \
         let &mut i32 m = @y; let *mut i32 r = m as *mut i32; *r = 1; m = 2; *r = 3;",
    ));
    // Taking a raw pointer is a use of the place at that moment.
    rejects(
        &main_with("let &mut i32 m = @x; let *i32 p = @x; m = 1;"),
        "cannot read `x` while it is borrowed exclusively (`&mut`)",
        &[BORROWED_MUT_HERE, "so it can't be read here", USED_AGAIN],
    );
    accepts(
        "extern fn external(*mut i32 pointer); \
         fn uses_raw_pointer() { var i32 value = 0; external(@value); value = 1; }",
    );
}

// ── References that outlive what they refer to (the former escape check) ─────

#[test]
fn references_into_parameters_may_be_returned() {
    for src in [
        "fn id(&i32 r) -> &i32 { return r; }",
        "fn first(&[2]i32 a) -> &i32 { return @a[1]; }",
        "fn fx(&P p) -> &i32 { return @p.x; }",
        "fn fx(&mut P p) -> &i32 { return @p.x; }",
        // A view passed by value carries references from the caller.
        "fn pass(V v) -> &i32 { return v.r; }",
        "fn wrap(&i32 r) -> W { return W(v = V(r = r)); }",
        // A view may be passed down.
        "fn read(V v) -> i32 { return v.r; }\n\
         fn f() -> i32 { let i32 x = 1; return read(V(r = @x)); }",
        "fn f() -> i32 { let i32 x = 1; let V v = V(r = @x); return v.r; }",
        // Stores through a parameter of references that come from parameters.
        "fn set(&mut C c, &i32 r) { c.cur = r; }",
        // Raw pointers are not tracked.
        "fn f() -> *i32 { let i32 x = 1; return @x; }",
        // Named results holding references into parameters.
        "fn pick(bool c, &i32 a, &i32 b) -> &i32 r { r = a; if c { r = b; } return; }",
        "fn wrap(&i32 a) -> V v, i32 n { v = V(r = a); n = 1; return; }",
        // A call may store references that come from parameters.
        "fn set(&mut C c, &i32 r) { c.cur = r; }\n\
         fn f(&mut C c, &i32 p) { set(c, p); }",
        // A value without references carries none of its base's.
        "fn pick(i32 n, &i32 p) -> &i32 { return p; }\n\
         fn f(&i32 p) -> &i32 { let i32 x = 1; let &i32 r = @x; return pick(r, p); }",
        "struct S { &i32 r; i32 n; }\n\
         fn f(&i32 p) -> S { let i32 x = 1; let S s = S(r = @x, n = 2); return S(r = p, n = s.n); }",
        // What a view parameter holds is read through the loop's reference
        // to it, not taken from where that reference points.
        "fn f(([1]&i32,) t) -> &i32 { for &i32 x in t.0 { return x; } return t.0[0]; }",
    ] {
        accepts(src);
    }
}

#[test]
fn references_to_function_storage_may_not_be_returned() {
    let local = "cannot return a reference to `x`: it is a local variable and ends with the \
                 function; return its value instead";
    for (src, message) in [
        ("fn f() -> &i32 { let i32 x = 1; return @x; }", local),
        (
            "fn f() -> &i32 { let i32 x = 1; let &i32 r = @x; return r; }",
            local,
        ),
        (
            "fn id(&i32 r) -> &i32 { return r; }\n\
             fn f() -> &i32 { let i32 x = 1; return id(@x); }",
            local,
        ),
        ("fn f() -> V { let i32 x = 1; return V(r = @x); }", local),
        (
            "fn f() -> W { let i32 x = 1; return W(v = V(r = @x)); }",
            local,
        ),
        (
            "fn f() -> (&i32, i32) { let i32 x = 1; return (@x, 2); }",
            local,
        ),
        ("fn f() -> [1]&i32 { let i32 x = 1; return [@x]; }", local),
        (
            "fn f(&i32 r) -> [2]&i32 { var [2]&i32 a = [r, r]; let i32 x = 1; \
             a[0, 1] = @x; return a; }",
            local,
        ),
        (
            "fn set(&mut C c, &i32 r) { c.cur = r; }\n\
             fn f(&i32 p) -> C { let i32 x = 1; var C c = C(cur = p); set(@c, @x); return c; }",
            local,
        ),
        // A store through a local reference reaches the local it points to.
        (
            "fn f(&i32 p) -> C { let i32 x = 2; var C s = C(cur = p); \
             let &mut C r = @s; r.cur = @x; return s; }",
            local,
        ),
        (
            "fn f(i32 p) -> &i32 { return @p; }",
            "cannot return a reference to parameter `p`: it is passed by value and ends \
             with the function; take the parameter by reference",
        ),
        (
            "impl P { fn own(self) -> &i32 { return @self.x; } }",
            "cannot return a reference to parameter `self`: it is passed by value and ends \
             with the function; take the parameter by reference",
        ),
        (
            "fn f() -> &i32 { return P.unit().get(); }",
            "cannot return a reference to a temporary value: it ends with the function",
        ),
        // Through a named result, by a bare `return;` or by value.
        ("fn f() -> &i32 r { let i32 x = 1; r = @x; return; }", local),
        (
            "fn f() -> &i32 r { let i32 x = 1; r = @x; return r; }",
            local,
        ),
        (
            "fn f(i32 p) -> V v { v = V(r = @p); return; }",
            "cannot return a reference to parameter `p`: it is passed by value and ends \
             with the function; take the parameter by reference",
        ),
    ] {
        let error = first_error(src);
        assert_eq!(error.kind.to_string(), message, "{src}");
        assert!(
            error
                .labels
                .iter()
                .any(|label| label.message.ends_with("is borrowed here")),
            "{src}: {:?}",
            error.labels
        );
    }
}

#[test]
fn references_to_function_storage_may_not_be_stored_through_parameters() {
    for (src, message) in [
        (
            "fn f(&mut C c) { let i32 x = 1; c.cur = @x; }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        (
            "fn f(&mut C c) { let &mut C d = c; let i32 x = 1; d.cur = @x; }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        (
            "fn f(&mut C c, i32 p) { c.cur = @p; }",
            "cannot store a reference to parameter `p` through parameter `c`: `p` is passed \
             by value and ends with the function; take the parameter by reference",
        ),
        // A callee may store one argument through another.
        (
            "fn set(&mut C c, &i32 r) { c.cur = r; }\n\
             fn f(&mut C c) { let i32 x = 1; set(c, @x); }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        // Every level of references is followed to the memory written.
        (
            "fn f(&mut C c) { let i32 x = 1; var &mut C r = c; let &mut &mut C rr = @r; \
             rr.cur = @x; }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        // Assigning several elements at once is tracked like one at a time.
        (
            "fn f(&mut [2]&i32 a) { let i32 x = 1; a[0, 1] = @x; }",
            "cannot store a reference to `x` through parameter `a`: `x` is a local variable \
             and ends with the function",
        ),
        (
            "fn f(&mut C c) { c.cur = P.unit().get(); }",
            "cannot store a reference to a temporary value through parameter `c`: it ends \
             with the function",
        ),
    ] {
        let error = first_error(src);
        assert_eq!(error.kind.to_string(), message, "{src}");
        assert!(
            error
                .labels
                .iter()
                .any(|label| label.message.ends_with("is borrowed here")),
            "{src}: {:?}",
            error.labels
        );
    }
}

// ── Per-field loans of views ──────────────────────────────────────────────────

/// Views for the per-field cases, and functions that use them whole.
const VIEWS: &str = "struct Pair { &mut i32 a; &mut i32 b; }\n\
    struct MV { &mut i32 r; }\n\
    struct Two { &i32 a; &i32 b; }\n\
    struct Outer2 { V a; V b; }\n\
    fn use_v(V v) {}\n\
    fn use_p(Pair p) {}\n\
    fn use_m(&mut i32 r) {}\n\
    fn use_o(Outer2 o) {}\n\
    fn use_t((&i32, &i32) t) {}\n\
    fn use_arr([2]V a) {}\n";

/// `body` as the body of `main`, with [`VIEWS`].
fn views(body: &str) -> String {
    format!("{VIEWS}{}", main_with(body))
}

const WRITTEN_HERE: &str = "so it can't be written here";

/// Asserts that `body` fails writing `place`, borrowed shared or not.
fn rejects_write(body: &str, place: &str, exclusive: bool) {
    let how = if exclusive {
        " exclusively (`&mut`)"
    } else {
        ""
    };
    rejects(
        &views(body),
        &format!("cannot write `{place}` while it is borrowed{how}"),
        &[
            &format!("`{place}` is borrowed{how} here"),
            WRITTEN_HERE,
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_field_keeps_only_its_own_loans() {
    accepts_newly(
        "pair_other_field_unused",
        &views("var Pair p = Pair(a = @x, b = @y); p.a = 1; y = 5; p.a = 2;"),
    );
    // `p.b` is used after `y` is written.
    rejects_write(
        "var Pair p = Pair(a = @x, b = @y); p.a = 1; y = 5; p.b = 2;",
        "y",
        true,
    );
    // Copying or passing all of `p` uses every field.
    rejects_write(
        "var Pair p = Pair(a = @x, b = @y); p.a = 1; y = 5; let Pair q = p; q.a = 2;",
        "y",
        true,
    );
    rejects_write(
        "var Pair p = Pair(a = @x, b = @y); x = 5; use_p(p);",
        "x",
        true,
    );
}

#[test]
fn reading_one_field_keeps_only_its_loans() {
    accepts_newly(
        "one_field_of_a_view_read",
        &views("var Two s = Two(a = @x, b = @y); let i32 m = s.a; y = 5; let i32 k = s.a;"),
    );
    rejects_write(
        "var Two s = Two(a = @x, b = @y); let i32 m = s.a; y = 5; let i32 k = s.b;",
        "y",
        false,
    );
}

#[test]
fn assigning_a_reference_field_ends_the_loan_of_its_old_value() {
    accepts_newly(
        "reference_field_replaced",
        &views("var V v = V(r = @x); v.r = @y; x = 3; use_v(v);"),
    );
    // Still pointing to `x`.
    rejects_write("var V v = V(r = @x); x = 3; use_v(v);", "x", false);
}

#[test]
fn a_copy_taken_before_a_field_is_replaced_keeps_its_loans() {
    // The reborrow of `v.r` is dropped with it, but `q` still carries the
    // loan on `x` it was made from.
    rejects_write(
        "var MV v = MV(r = @x); var &mut i32 q = v.r; var i32 z = 0; v.r = @z; x = 1; use_m(q);",
        "x",
        true,
    );
    rejects_write(
        "var V v = V(r = @x); let V w = v; v.r = @y; x = 1; use_v(w);",
        "x",
        false,
    );
}

#[test]
fn a_field_without_references_gets_no_loan_when_a_view_is_split() {
    // The call result carries its loans at its root; assigning `v.r` splits
    // them into the fields, and `v.k`, an `i32`, takes none.
    let src = |write: &str| {
        format!(
            "struct VK {{ &i32 r; i32 k; }}\n\
             fn id(VK v) -> VK {{ return v; }}\n\
             fn show(VK v) {{}}\n\
             fn main() {{ var i32 x = 1; var i32 y = 2; var VK v = id(VK(r = @x, k = 0)); \
             {write} x = 3; show(v); }}"
        )
    };
    accepts_newly(
        "reference_field_of_a_call_result_replaced",
        &src("v.r = @y;"),
    );
    rejects(
        &src("v.k = 1;"),
        "cannot write `x` while it is borrowed",
        &[
            "`x` is borrowed here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_loan_ends_only_when_every_path_ends_it() {
    accepts_newly(
        "reference_field_replaced_on_both_branches",
        &views(
            "var i32 z = 3; var V v = V(r = @x); if c { v.r = @y; } else { v.r = @z; } x = 1; use_v(v);",
        ),
    );
    rejects_write(
        "var V v = V(r = @x); if c { v.r = @y; } x = 1; use_v(v);",
        "x",
        false,
    );
    // The loop may not run.
    rejects_write(
        "var V v = V(r = @x); var u32 k = 0; while k < 3 { v.r = @y; k += 1; } x = 1; use_v(v);",
        "x",
        false,
    );
    // The `break` path does not replace it.
    rejects_write(
        "var V v = V(r = @x); var u32 k = 0; \
         while k < 3 { k += 1; if c { v.r = @y; continue; } break; } x = 1; use_v(v);",
        "x",
        false,
    );
}

#[test]
fn nested_tuple_and_array_fields_are_replaced_alone() {
    accepts_newly(
        "nested_reference_field_replaced",
        &views(
            "var i32 z = 3; var Outer2 o = Outer2(a = V(r = @x), b = V(r = @y)); o.a.r = @z; x = 1; use_o(o);",
        ),
    );
    rejects_write(
        "var i32 z = 3; var Outer2 o = Outer2(a = V(r = @x), b = V(r = @y)); o.a.r = @z; y = 1; use_o(o);",
        "y",
        false,
    );
    accepts_newly(
        "tuple_reference_field_replaced",
        &views("var i32 z = 3; var (&i32, &i32) t = (@x, @y); t.0 = @z; x = 1; use_t(t);"),
    );
    rejects_write(
        "var i32 z = 3; var (&i32, &i32) t = (@x, @y); t.0 = @z; y = 1; use_t(t);",
        "y",
        false,
    );
    accepts_newly(
        "constant_element_reference_field_replaced",
        &views(
            "var i32 z = 3; var [2]V arr = [V(r = @x), V(r = @y)]; arr[0].r = @z; x = 1; use_arr(arr);",
        ),
    );
    rejects_write(
        "var i32 z = 3; var [2]V arr = [V(r = @x), V(r = @y)]; arr[0].r = @z; y = 1; use_arr(arr);",
        "y",
        false,
    );
    // A runtime index may be either element: nothing is replaced.
    rejects_write(
        "var i32 z = 3; var [2]V arr = [V(r = @x), V(r = @y)]; arr[i].r = @z; x = 1; use_arr(arr);",
        "x",
        false,
    );
}

#[test]
fn a_field_loaded_through_a_reference_carries_only_its_loans() {
    accepts_newly(
        "field_loaded_through_a_reference",
        &views(
            "var Two s = Two(a = @x, b = @y); let &Two rs = @s; let &i32 q = rs.a; y = 5; let i32 k = q;",
        ),
    );
    rejects_write(
        "var Two s = Two(a = @x, b = @y); let &Two rs = @s; let &i32 q = rs.b; y = 5; let i32 k = q;",
        "y",
        false,
    );
}

// ── Monotonicity ──────────────────────────────────────────────────────────────

/// Every probe of `tests/borrowck_probes`, in both modes: the precise
/// check reports no error the old one does not, and accepts what the old
/// one rejects only for the probes in [`NEWLY_ACCEPTED`].
#[test]
fn probes_only_gain_in_precision() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/borrowck_probes");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("probe directory") {
        let path = entry.expect("probe entry").path();
        if path.is_dir() {
            for inner in std::fs::read_dir(&path).expect("probe directory") {
                files.push(inner.expect("probe entry").path());
            }
        } else {
            files.push(path);
        }
    }
    files.sort();
    let mut newly = Vec::new();
    let mut rejected_checked = Vec::new();
    for path in files
        .iter()
        .filter(|path| path.extension().is_some_and(|e| e == "xe"))
    {
        let name = path
            .file_stem()
            .and_then(|n| n.to_str())
            .expect("probe name");
        let src = std::fs::read_to_string(path).expect("probe source");
        let tokens = lex(&src).expect("lexing should succeed");
        let ast = Parser::new(&tokens)
            .parse_program()
            .expect("parsing should succeed");
        let Ok(thir) = check_program(&ast, &TARGET) else {
            panic!("probe `{name}` should type-check");
        };
        let program = build_mir(&thir).expect("MIR construction should succeed");
        let mut precise = program.clone();
        let mut old = program.clone();
        let old_result = analyze_program_with_mode(&mut old, &TARGET, BorrowMode::Whole);
        let result = analyze_program_with_mode(&mut precise, &TARGET, BorrowMode::Places);
        for (listed, _) in NEWLY_REJECTED {
            if let Some(function) = listed.strip_prefix(&format!("{name}::")) {
                let rejected = result.as_ref().err().is_some_and(|errors| {
                    errors.to_string().contains(&format!("of `{function}` at"))
                });
                assert!(rejected, "`{listed}` should be rejected");
                rejected_checked.push(*listed);
            }
        }
        match result {
            Err(errors) => assert_old_errors_too(&program, &errors, name),
            Ok(()) if old_result.is_err() => {
                assert!(
                    NEWLY_ACCEPTED.iter().any(|(listed, _)| *listed == name),
                    "probe `{name}` is newly accepted but not in `NEWLY_ACCEPTED`"
                );
                newly.push(name.to_owned());
            }
            Ok(()) => {}
        }
    }
    // Every listed probe is still one.
    for (name, _) in NEWLY_ACCEPTED {
        if files
            .iter()
            .any(|path| path.file_stem().and_then(|n| n.to_str()) == Some(name))
        {
            assert!(
                newly.iter().any(|found| found == name),
                "probe `{name}` is listed in `NEWLY_ACCEPTED` but not newly accepted"
            );
        }
    }
    // Every `probe::function` of `NEWLY_REJECTED` was found and checked: a
    // probe renamed or removed must not silently drop its entry's check.
    for (listed, _) in NEWLY_REJECTED {
        if listed.contains("::") {
            assert!(
                rejected_checked.contains(listed),
                "`{listed}` in `NEWLY_REJECTED` names no probe"
            );
        }
    }
}

// ── Reference loop variables ────────────────────────────────────────────────
//
// A `for` over a named array borrows it until the loop's last use of it:
// `&mut` when the loop variable gives mutable access to something in the
// array (a `&mut` to each element, or a copy of an element holding a
// `&mut`), `&` otherwise. Each iteration's reference variable reborrows its
// element through that borrow.

#[test]
fn a_mut_loop_variable_writes_the_array() {
    accepts(&main_with(
        "for &mut i32 e in a { e = 0 if e > 2; } x = a[0];",
    ));
    accepts(&main_with(
        "for &mut i32 e in a with k where e > 1 { e = i32.checked(k); } a[0] = 1;",
    ));
}

#[test]
fn a_mut_loop_excludes_other_paths_to_the_array() {
    // Reading the array another way inside the loop.
    rejects(
        &main_with("for &mut i32 e in a { e = a[0]; }"),
        "cannot read `a[0]` while `a` is borrowed exclusively (`&mut`)",
        &[
            "`a` is borrowed exclusively (`&mut`) here, for the whole loop",
            "so `a[0]` can't be read here",
        ],
    );
    // Writing it.
    rejects(
        &main_with("for &mut i32 e in a { a[1] = e; }"),
        "cannot write `a[1]` while `a` is borrowed exclusively (`&mut`)",
        &[
            "`a` is borrowed exclusively (`&mut`) here, for the whole loop",
            "so `a[1]` can't be written here",
        ],
    );
    // Through a reference made before the loop and used in it.
    rejects(
        &main_with("let &[4]i32 r = @a; for &mut i32 e in a { e = r[0]; }"),
        "cannot borrow `a` exclusively (`&mut`) while it is borrowed",
        &[
            "`a` is borrowed here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_shared_loop_lets_the_body_read_the_array() {
    accepts(&main_with(
        "var i32 s = 0; for &i32 e in a { s += e + a[0]; }",
    ));
    rejects(
        &main_with("for &i32 e in a { a[0] = e; }"),
        "cannot write `a[0]` while `a` is borrowed",
        &[
            "`a` is borrowed here, for the whole loop",
            "so `a[0]` can't be written here",
        ],
    );
}

#[test]
fn nested_mut_loops_over_one_array_conflict() {
    rejects(
        &main_with("for &mut i32 e in a { for &mut i32 f in a { e = f + 1; } }"),
        "cannot borrow `a` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`a` is borrowed exclusively (`&mut`) here, for the whole loop",
            "so it can't be borrowed exclusively here",
        ],
    );
    // Copies of `&mut` elements borrow the array `&mut` as well.
    rejects(
        &main_with(
            "var [1]&mut i32 refs = [@x]; \
             for &mut i32 v in refs { for &mut i32 w in refs { v = 1; w = 2; } }",
        ),
        "cannot borrow `refs` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`refs` is borrowed exclusively (`&mut`) here, for the whole loop",
            "so it can't be borrowed exclusively here",
        ],
    );
    accepts(&main_with(
        "for &i32 e in a { for &i32 f in a { x = e + f; } }",
    ));
}

#[test]
fn a_mut_loop_variable_cannot_outlive_its_array() {
    // Returned from a function whose parameter is the array: it points
    // into the caller's array.
    accepts(
        "fn first(&mut [4]i32 a) -> &mut i32 { for &mut i32 e in a { return e; } return @a[0]; }",
    );
    // Stored somewhere that outlives a local array.
    rejects(
        "fn f() -> &mut i32 { var [2]i32 a = [1, 2]; for &mut i32 e in a { return e; } \
         return @a[0]; }",
        "cannot return a reference to `a`: it is a local variable and ends with the function; \
         return its value instead",
        &["`a` is borrowed here", "and returned here"],
    );
    rejects(
        &main_with(
            "var &mut i32 keep = @x; if c { var [2]i32 b = [1, 2]; \
             for &mut i32 e in b { keep = e; } } keep = 1;",
        ),
        "a reference to `b` is used after its block ends; declare `b` outside the block to keep it",
        &[
            "`b` is borrowed here",
            "`b` ends with this block",
            "but the reference is used again here",
        ],
    );
}

#[test]
fn copies_of_mut_elements_reborrow_through_the_loop() {
    // A single loop over an array of `&mut` writes what they refer to.
    accepts(&main_with(
        "var [2]&mut i32 refs = [@x, @y]; for &mut i32 v in refs { v = 3; }",
    ));
    accepts("fn bump([2]&mut i32 refs) { for &mut i32 v in refs { v += 1; } }");
    // A reference to each slot reseats it.
    accepts(
        "fn reseat(&mut [1]&mut i32 refs, &mut i32 other) { \
         for &mut &mut i32 s in refs { s = other; break; } }",
    );
    // Known false positive: a reborrow through the loop's `&mut` to a
    // by-value parameter carries the loan on the parameter, though it
    // points into the caller's memory. Returning `t.0[0]` itself works.
    rejects(
        "fn f(([1]&mut i32,) t) -> &mut i32 { for &mut i32 v in t.0 { return v; } \
         return t.0[0]; }",
        "cannot return a reference to parameter `t`: it is passed by value and ends with the \
         function; take the parameter by reference",
        &["`t.0` is borrowed here", "and returned here"],
    );
    accepts("fn f(([1]&mut i32,) t) -> &mut i32 { return t.0[0]; }");
}

// ── Slices ──────────────────────────────────────────────────────────────────
//
// A slice is a reference to elements: `@a[2 until 4]` borrows `a[2]` and
// `a[3]`, and only those when the bounds are constants.

#[test]
fn constant_ranges_are_disjoint() {
    accepts(&main_with(
        "let []mut i32 p = @a[0 until 2]; let []mut i32 q = @a[2 to last]; \
             p[0] = q[0]; q[1] = p[1];",
    ));
    accepts(&main_with(
        "let []mut i32 p = @a[0 until 2]; a[3] = 1; p[0] = a[2];",
    ));
    // An index in a range counts from its start: `a[1 until 3][1]` is `a[2]`.
    accepts(&main_with(
        "let &mut i32 m = @a[1 until 3][1]; a[1] = 5; m = 2;",
    ));
    rejects(
        &main_with("let []mut i32 p = @a[0 until 3]; let []mut i32 q = @a[2 to last]; p[0] = 1;"),
        "cannot borrow `a[2 until 4]` exclusively (`&mut`) while `a[0 until 3]` is already \
         borrowed exclusively",
        &[
            "`a[0 until 3]` is borrowed exclusively (`&mut`) here",
            "so `a[2 until 4]` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
    rejects(
        &main_with("let &mut i32 m = @a[1 until 3][1]; a[2] = 5; m = 2;"),
        "cannot write `a[2]` while it is borrowed exclusively (`&mut`)",
        &[
            "`a[2]` is borrowed exclusively (`&mut`) here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
    // A runtime bound may be anywhere.
    rejects(
        &main_with("let []mut i32 p = @a[0 until i]; let []mut i32 q = @a[2 to last]; p[0] = 1;"),
        "cannot borrow `a[2 until 4]` exclusively (`&mut`) while `a[_ until _]` is already \
         borrowed exclusively",
        &[
            "`a[_ until _]` is borrowed exclusively (`&mut`) here",
            "so `a[2 until 4]` can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_slice_of_a_slice_reborrows_it() {
    accepts("fn f([]mut i32 s) { let []mut i32 t = @s[0 until 2]; s[3] = 1; t[0] = 2; }");
    rejects(
        "fn f([]mut i32 s) { let []mut i32 t = @s[0 until 2]; s[1] = 1; t[0] = 2; }",
        "cannot write `s[1]` while `s[0 until 2]` is borrowed exclusively (`&mut`)",
        &[
            "`s[0 until 2]` is borrowed exclusively (`&mut`) here",
            "so `s[1]` can't be written here",
            USED_AGAIN,
        ],
    );
    // The length is in the slice, not in its elements: reading it while
    // they are reborrowed is fine, and so is a bounds check.
    accepts("fn f([]mut i32 s) { let []mut i32 t = s; let usize n = s.length; t[0] = 2; }");
    rejects(
        "fn f([]mut i32 s) { let []mut i32 t = s; let i32 v = s[0]; t[0] = 2; }",
        "cannot read `s[0]` while `s` is borrowed exclusively (`&mut`)",
        &[
            "`s` is borrowed exclusively (`&mut`) here",
            "so `s[0]` can't be read here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_slice_cannot_outlive_its_elements() {
    rejects(
        "fn f() -> []i32 { var [2]i32 a = [1, 2]; return @a; }",
        "cannot return a reference to `a`: it is a local variable and ends with the function; \
         return its value instead",
        &["`a` is borrowed here", "and returned here"],
    );
    accepts("fn f(&[4]i32 a) -> []i32 { return @a[1 until 3]; }");
    accepts("fn f([]i32 s) -> []i32 { return @s[1 to last]; }");
}

#[test]
fn a_mut_slice_is_not_copied_through_a_shared_reference() {
    rejects(
        "struct Buf { []mut u8 bytes; }\n\
         fn f(&Buf b) -> []mut u8 { return b.bytes; }",
        "cannot copy the `&mut` in `b.bytes`: it is reached through `b`, which is read-only (`&`)",
        &["copied here"],
    );
    accepts(
        "struct Buf { []mut u8 bytes; }\n\
         fn f(&Buf b) -> []u8 { return b.bytes; }\n\
         fn g(&Buf b) -> usize { return b.bytes.length; }",
    );
}

#[test]
fn a_returned_slice_borrows_the_whole_parameter() {
    // Known false positive: a summary keeps the range as `[_]`, so the
    // caller sees all of `a` borrowed, though only `a[0 until 2]` is.
    rejects(
        "fn head(&mut [4]i32 a) -> []mut i32 { return @a[0 until 2]; }\n\
         fn f() { var [4]i32 a = [1, 2, 3, 4]; let []mut i32 h = head(@a); a[3] = 0; h[0] = 1; }",
        "cannot write `a[3]` while `a[_ until _]` is borrowed exclusively (`&mut`)",
        &[
            "`a[_ until _]` is borrowed exclusively (`&mut`) here",
            "so `a[3]` can't be written here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn slice_element_writes_read_the_slice_before_storing() {
    // The write of `s[0]` is reserved while the value is computed, as for
    // an element behind a `&mut [N]T`: the value may read the slice.
    let helpers = "fn id(i32 x) -> i32 { return x; }\n\
                   fn n(usize x) -> usize { return x; }\n\
                   fn put([]mut i32 t) -> i32 { t[0] = 9; return 1; }\n";
    for body in [
        "s[0] = id(s[1]);",
        "s[0] = s[n(0)];",
        "s[n(1)] = s[n(1)] + 0;",
        "s[0] = id(5) + s[1];",
        "s[n(1) until n(6)] = s[n(0) until n(5)];",
        "var [2]i32 b = [0, 1]; let []mut i32 u = @b; u[0] = id(u[1]);",
    ] {
        accepts(&format!("{helpers}fn f([]mut i32 s) {{ {body} }}"));
    }
    // A value that changes the slice still conflicts with the write.
    rejects(
        &format!("{helpers}fn f([]mut i32 s) {{ s[0] = put(s); }}"),
        "cannot borrow `s` exclusively (`&mut`) while `s[0]` is borrowed",
        &[
            "`s[0]` is reserved here for an assignment through it",
            "so `s` can't be borrowed exclusively here: `put` writes `s[_]`",
            USED_AGAIN,
        ],
    );
}

#[test]
fn a_temporary_walked_by_reference_is_named_as_such() {
    rejects(
        "fn mk(i32 v) -> [3]i32 { return [v, v, v]; }\n\
         fn f(bool c) -> i32 { var i32 z = 0; var &i32 keep = @z; \
         if c { for &i32 x in mk(7) { keep = x; } } return keep; }",
        "a reference into a temporary value is used after the value ends; store the value in \
         a variable declared where the reference is used",
        &[
            "a temporary value is borrowed here",
            "the temporary value ends here",
            "but the reference is used again here",
        ],
    );
}

#[test]
fn known_false_positive_a_loop_reference_stored_into_the_caller() {
    // Each iteration borrows `a[_]` with a runtime index, and the
    // reference stored through `out` stays live in the caller: the next
    // iteration's borrow conflicts with it, though they are different
    // elements. With a local, the store is dead by the next iteration.
    rejects(
        "fn stash(&mut &mut i32 out, []mut i32 a) { for &mut i32 x in a { out = x; } }",
        "cannot borrow `a[_]` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`a[_]` is borrowed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
    accepts(
        "fn f([]mut i32 a) { var i32 z = 0; var &mut i32 keep = @z; \
         for &mut i32 x in a { keep = x; } keep = 7; }",
    );
}

// ── Range places ────────────────────────────────────────────────────────────
//
// A copy, a comparison or a loop over a range reads and writes its elements
// one by one: it conflicts with loans of them, and of nothing else.

#[test]
fn copies_write_the_target_and_read_the_value() {
    accepts(&main_with(
        "var [4]i32 b = a; b[0 to last] = a[last to 0]; a[0 until 2] = a[2 until 4]; \
         let []mut i32 s = @a; s[0 until 3] = s[1 to last];",
    ));
    // A view of other elements stays usable.
    accepts(&main_with(
        "let []i32 p = @a[0 until 2]; var [2]i32 b = [0, 0]; b[0 to last] = a[2 to last]; \
         let i32 v = p[0];",
    ));
    rejects(
        &main_with(
            "let []i32 p = @a; var [4]i32 b = a; a[0 to last] = b[last to 0]; let i32 v = p[0];",
        ),
        "cannot write `a[_]` while `a` is borrowed",
        &[
            "`a` is borrowed here",
            "so `a[_]` can't be written here",
            USED_AGAIN,
        ],
    );
    rejects(
        &main_with(
            "var [4]i32 b = a; let []mut i32 p = @a; b[0 to last] = a[last to 0]; p[0] = 1;",
        ),
        "cannot read `a[_]` while `a` is borrowed exclusively (`&mut`)",
        &[
            "`a` is borrowed exclusively (`&mut`) here",
            "so `a[_]` can't be read here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn comparisons_and_loops_over_ranges_read_their_elements() {
    accepts(&main_with(
        "let []i32 p = @a; if a[0 until 2] == p[last to 2] { x = 2; } \
         for i32 v in a[last to 0] { x = v; } let i32 w = p[0];",
    ));
    rejects(
        &main_with("let []mut i32 p = @a; if a[0 until 2] == a[last to 2] { x = 2; } p[0] = 1;"),
        "cannot read `a[_]` while `a` is borrowed exclusively (`&mut`)",
        &[
            "`a` is borrowed exclusively (`&mut`) here",
            "so `a[_]` can't be read here",
            USED_AGAIN,
        ],
    );
    // A loop over a range borrows the range for the whole loop.
    rejects(
        &main_with("for &mut i32 v in a[last to 0] { a[0] = 1; v = 2; }"),
        "cannot write `a[0]` while `a` is borrowed exclusively (`&mut`)",
        &[
            "`a` is borrowed exclusively (`&mut`) here, for the whole loop",
            "so `a[0]` can't be written here",
        ],
    );
}

// ── Strings ─────────────────────────────────────────────────────────────────
//
// A string literal is static data: no loan, so it outlives everything. A
// cut of a `str` reborrows the text the `str` refers to.

#[test]
fn literals_are_static_and_cuts_borrow_their_text() {
    accepts("fn f() -> str { return \"static\"; }");
    accepts("fn f() -> []u8 { let []u8 b = \"bytes\"; return b; }");
    accepts("fn f(str s) -> str { return @s[1 to last]; }");
    accepts(
        "fn first(str s) -> str { return @s[0 until 1]; }\n\
         fn f() -> str { return first(\"text\"); }",
    );
    // A `[N]u8` from a literal is a local copy: returning a view of it
    // returns a view of the local.
    rejects(
        "fn f() -> []u8 { let [4]u8 tag = \"RIFF\"; return @tag; }",
        "cannot return a reference to `tag`: it is a local variable and ends with the \
         function; return its value instead",
        &["`tag` is borrowed here", "and returned here"],
    );
}

/// A copy reads its source while it writes its destination: a view of the
/// destination that ends at the copy still conflicts, rather than letting
/// the two ranges overlap in one `memcpy`.
#[test]
fn a_copy_conflicts_with_a_view_of_its_destination_ending_there() {
    rejects(
        "fn f() { var [5]i32 a = [1, 2, 3, 4, 5]; let []i32 p = @a; \
         a[1 until 4] = p[0 until 3]; }",
        "cannot write `a[1 until 4]` while `a` is borrowed",
        &[
            "`a` is borrowed here",
            "so `a[1 until 4]` can't be written here",
        ],
    );
    rejects(
        "fn f() { var [5]i32 a = [1, 2, 3, 4, 5]; let []i32 p = @a[1 to last]; \
         a[0 until 3] = p[0 until 3]; }",
        "cannot write `a[0 until 3]` while `a[1 until 5]` is borrowed",
        &[
            "`a[1 until 5]` is borrowed here",
            "so `a[0 until 3]` can't be written here",
        ],
    );
    // A view of another array is no conflict.
    accepts(
        "fn f() { var [5]i32 a = [1, 2, 3, 4, 5]; let [5]i32 b = a; let []i32 p = @b; \
         a[1 until 4] = p[0 until 3]; }",
    );
}

/// An index into a view of a range counts from the range's start, also
/// when the loan of the view and the index are put together: `s[0][1]` of
/// `@a[1 until 2]` is `a[1][1]`, not `a[0][1]`.
#[test]
fn an_index_into_a_view_of_a_range_counts_from_its_start() {
    let array = "let i32 local = 5; \
                 let [2][2]&i32 a = [[@0x10, @0x10], [@0x10, @local]]; \
                 let [][2]&i32 s = @a[1 until 2];";
    rejects(
        &format!("fn f() -> &i32 {{ {array} return s[0][1]; }}"),
        "cannot return a reference to `local`: it is a local variable and ends with the \
         function; return its value instead",
        &["`local` is borrowed here", "and returned here"],
    );
    accepts_newly(
        "index_into_a_view_of_a_range",
        &format!("fn f() -> &i32 {{ {array} return s[0][0]; }}"),
    );
}

/// The length of a view is a number: it carries no loan.
#[test]
fn the_length_of_a_view_carries_no_loan() {
    accepts("fn g([3]i32 a) -> usize { let []i32 s = @a; return s.length; }");
}

/// The length of an array behind a pointer or reference is a constant,
/// but still reads the pointer: it must be initialized.
#[test]
fn an_array_length_reads_the_pointer_to_the_array() {
    for (ty, length) in [("*[3]u8", "(*p).length"), ("&[3]u8", "p.length")] {
        let error = first_error(&format!("fn f() {{ var {ty} p; let usize n = {length}; }}"));
        let message = error.to_string();
        assert!(
            message.ends_with("local `p` may be used before it is initialized"),
            "{message}"
        );
    }
    // Only the pointer: the array may be borrowed exclusively meanwhile,
    // as for the length of a slice.
    for ty in ["&mut [3]i32", "[]mut i32"] {
        accepts(&format!(
            "fn f({ty} p) -> usize {{ let &mut i32 r = @p[0]; let usize n = p.length; r = 7; return n; }}"
        ));
    }
    // And still a constant bound.
    accepts(
        "fn f(&mut [4]i32 p) { let []mut i32 a = @p[0 until 2]; \
         let []mut i32 b = @p[2 until p.length]; a[0] = 1; b[0] = 2; }",
    );
}

// ── Copies of views stored in an argument's target ────────────────────────────

/// The first error for `src`, which the old whole-value mode must reject
/// too, maybe elsewhere: it keeps the argument of a call borrowed, so it
/// reports the next use of that argument first.
fn first_error_newly_placed(src: &str) -> String {
    let mut program = built(src);
    let errors =
        analyze_program(&mut program, &TARGET).expect_err(&format!("expected an error in\n{src}"));
    assert!(!accepted_in(src, BorrowMode::Whole), "{src}");
    let error = errors.0.into_iter().next().expect("at least one error");
    error.kind.to_string()
}

/// A lexer over `src`, with the methods the tests below call.
const LEXER: &str = "struct Token { str text; i32 kind; }\n\
    struct Lex { str src; str tok; Token last_token; usize pos; }\n\
    impl Lex {\n\
        fn word(&mut self) -> str { self.pos += 1; return self.src; }\n\
        fn part(&mut self, usize i, usize j) -> str { self.pos = j; return @self.src[i until j]; }\n\
        fn token(&mut self) -> Token { self.pos += 1; return Token(text = @self.src[0 until self.pos], kind = 1); }\n\
        fn keep(&mut self) -> Token { self.last_token = self.token(); return self.last_token; }\n\
        fn mark(&mut self) { self.tok = self.src; }\n\
        fn advance(&mut self) { self.src = @self.src[1 to last]; self.pos += 1; }\n\
        fn bump(&mut self) { self.pos += 1; }\n\
        fn skip(&mut self, usize n) -> str { if n == 0 { return self.src; } self.pos += 1; return self.skip(n - 1); }\n\
        fn even(&mut self, usize n) -> str { if n == 0 { return self.src; } return self.odd(n - 1); }\n\
        fn odd(&mut self, usize n) -> str { if n == 0 { return self.tok; } return self.even(n - 1); }\n\
        fn swap_in(&mut self, str t) -> str { let str old = self.src; self.src = t; return old; }\n\
        fn set(&mut self, str t) -> str { self.src = t; return self.src; }\n\
        fn pos_ref(&mut self) -> &usize { return @self.pos; }\n\
    }\n\
    fn make(str s) -> Lex { return Lex(src = s, tok = \"\", last_token = Token(text = \"\", kind = 0), pos = 0); }\n\
    fn use_str(str s) {}\n\
    fn use_token(Token t) {}\n";

#[test]
fn a_copy_of_a_stored_view_does_not_keep_its_holder_borrowed() {
    let lexer = |body: &str| format!("{LEXER}fn main() {{ var Lex p = make(\"ab\"); {body} }}");
    accepts_newly(
        "held_str",
        &lexer("let str a = p.word(); let str b = p.word(); use_str(a); use_str(b);"),
    );
    accepts_newly(
        "held_part_of_a_view",
        &lexer(
            "let str a = p.part(0, 1); let str b = p.part(1, 2); p.src = \"\"; \
             use_str(a); use_str(b);",
        ),
    );
    accepts_newly(
        "held_in_a_struct",
        &lexer("let Token a = p.token(); let Token b = p.token(); use_token(a); use_token(b);"),
    );
    accepts_newly(
        "held_view_moved_to_another_field",
        &lexer("p.mark(); p.mark(); use_str(p.tok);"),
    );
    accepts_newly(
        "held_view_advanced",
        &lexer("let str a = p.word(); p.advance(); p.advance(); use_str(a); use_str(p.src);"),
    );
    accepts_newly(
        "held_token_stored_and_returned",
        &lexer("let Token a = p.keep(); let Token b = p.keep(); use_token(a); use_token(b);"),
    );
    accepts_newly(
        "held_through_recursion",
        &lexer(
            "let str a = p.skip(3); let str b = p.even(2); let str c = p.odd(2); p.bump(); \
             use_str(a); use_str(b); use_str(c);",
        ),
    );
    accepts_newly(
        "view_behind_a_reference_beside_a_mut_call",
        &lexer("let str t = @p.src[0 until 1]; p.bump(); p.word(); use_str(t);"),
    );
    accepts_newly(
        "held_reference",
        "struct R { &i32 r; usize pos; } \
         impl R { fn next(&mut self) -> &i32 { self.pos += 1; return self.r; } } \
         fn main() -> i32 { let i32 x = 4; var R p = R(r = @x, pos = 0); \
         let &i32 a = p.next(); let &i32 b = p.next(); return a + b; }",
    );
    accepts_newly(
        "held_through_a_mut_parameter",
        &format!(
            "{LEXER}fn two(&mut Lex p) -> Token {{ let str a = p.word(); let str b = p.part(0, 1); \
             use_str(a); use_str(b); return p.token(); }} \
             fn main() {{ var Lex p = make(\"ab\"); let Token a = two(@p); let Token b = two(@p); \
             use_token(a); use_token(b); }}"
        ),
    );
    accepts_newly(
        "held_by_an_embedded_struct",
        &format!(
            "{LEXER}struct Parser {{ i32 depth; Lex lex; }} \
             impl Parser {{ fn next(&mut self) -> str {{ self.depth += 1; return self.lex.word(); }} }} \
             fn main() {{ var Parser q = Parser(depth = 0, lex = make(\"ab\")); \
             let str a = q.next(); let str b = q.next(); use_str(a); use_str(b); }}"
        ),
    );
    accepts_newly(
        "held_returned_after_the_struct_ends",
        &format!(
            "{LEXER}fn first(str text) -> str {{ var Lex p = make(text); p.bump(); return p.word(); }} \
             fn main() {{ let str a = first(\"ab\"); use_str(a); }}"
        ),
    );
}

/// The source of every program below is text on the stack, viewed by
/// `p.src`: each keeps a view of it too long, or changes it meanwhile.
#[test]
fn a_copy_of_a_stored_view_borrows_what_the_view_does() {
    // A slice of `buf` in place of `str`, so that the text can change.
    const VIEW: &str = "struct S { []u8 src; []u8 tok; usize pos; }\n\
        impl S {\n\
            fn word(&mut self) -> []u8 { self.pos += 1; return self.src; }\n\
            fn part(&mut self) -> []u8 { self.pos += 1; return @self.src[0 until self.pos]; }\n\
            fn mark(&mut self) { self.tok = self.src; }\n\
            fn set(&mut self, []u8 t) -> []u8 { self.src = t; return self.src; }\n\
            fn swap_in(&mut self, []u8 t) -> []u8 { let []u8 old = self.src; self.src = t; return old; }\n\
            fn even(&mut self, usize n) -> []u8 { if n == 0 { return self.src; } return self.odd(n - 1); }\n\
            fn odd(&mut self, usize n) -> []u8 { if n == 0 { return self.tok; } return self.even(n - 1); }\n\
            fn skip(&mut self, usize n) -> []u8 { if n == 0 { return self.src; } return self.skip(n - 1); }\n\
        }\n\
        fn through(&mut S s) -> []u8 { return s.word(); }\n\
        fn use_it([]u8 s) {}\n";
    let rejected = |body: &str, message: &str| {
        let src = format!(
            "{VIEW}fn main(bool c) {{ let [2]u8 other = [3, 4]; var [2]u8 buf = [1, 2]; \
             var S p = S(src = @buf, tok = @other, pos = 0); {body} }}"
        );
        let error = first_error_newly_placed(&src);
        assert!(error.contains(message), "{error}\n{src}");
    };
    let written = "cannot write `buf[0]` while `buf` is borrowed";
    for method in ["word()", "part()", "skip(2)", "even(3)", "odd(3)"] {
        rejected(
            &format!("let []u8 a = p.{method}; buf[0] = 9; use_it(a);"),
            written,
        );
    }
    rejected("let []u8 a = through(@p); buf[0] = 9; use_it(a);", written);
    // Moved to another field, then read there.
    rejected(
        "p.mark(); p.src = @other; buf[0] = 9; use_it(p.tok);",
        written,
    );
    // Replaced before it is read, and after: both views reach the result.
    let ends = "a reference to `l` is used after its block ends";
    rejected(
        "var []u8 a = @other; if c { let [2]u8 l = [5, 6]; a = p.set(@l); p.src = @other; } \
         use_it(a);",
        ends,
    );
    rejected(
        "if c { let [2]u8 l = [5, 6]; let []u8 a = p.swap_in(@l); } use_it(p.src);",
        ends,
    );
    rejected(
        "let []u8 a = p.swap_in(@other); buf[0] = 9; use_it(a);",
        written,
    );
    // The text ends before the result, which outlives the holder too.
    rejected(
        "var []u8 a = @other; if c { let [2]u8 l = [5, 6]; \
         var S q = S(src = @l, tok = @other, pos = 0); a = q.word(); } use_it(a);",
        ends,
    );
    let src = format!(
        "{VIEW}fn f() -> []u8 {{ let [2]u8 l = [5, 6]; \
         var S q = S(src = @l, tok = @l, pos = 0); return q.word(); }}"
    );
    let error = first_error_newly_placed(&src);
    assert!(
        error.contains("cannot return a reference to `l`"),
        "{error}"
    );
}

/// What stays a borrow of the argument: its own storage, a `&mut` or
/// `[]mut` stored there, and views reached through one, through another
/// reference, or in an array.
#[test]
fn a_result_that_is_not_a_copy_of_a_field_view_keeps_the_argument_borrowed() {
    let kept = |items: &str, setup: &str, again: &str| {
        let src = format!(
            "fn use_i(i32 x) {{}} fn use_z(usize x) {{}} {items} fn main() {{ {setup} {again} }}"
        );
        let error = first_error_newly_placed(&src);
        assert!(error.starts_with("cannot "), "{error}\n{src}");
    };
    kept(
        "struct Lex { str src; usize pos; } \
         impl Lex { fn at(&mut self) -> &usize { return @self.pos; } fn bump(&mut self) { self.pos += 1; } }",
        "var Lex p = Lex(src = \"ab\", pos = 0); let &usize a = p.at(); p.bump();",
        "use_z(a);",
    );
    kept(
        "struct HM { &mut i32 r; } impl HM { fn get(&mut self) -> &mut i32 { return self.r; } }",
        "var i32 x = 1; var HM m = HM(r = @x); let &mut i32 a = m.get(); let &mut i32 b = m.get();",
        "a = 1; b = 2;",
    );
    kept(
        "struct HM { &mut i32 r; } impl HM { fn get(&mut self) -> &i32 { return self.r; } \
         fn put(&mut self) { self.r = 5; } }",
        "var i32 x = 1; var HM m = HM(r = @x); let &i32 a = m.get(); m.put();",
        "use_i(a);",
    );
    kept(
        "struct HM { []mut i32 s; } impl HM { fn get(&mut self) -> []i32 { return @self.s[0 until 1]; } \
         fn put(&mut self) { self.s[0] = 5; } }",
        "var [2]i32 x = [1, 2]; var HM m = HM(s = @x); let []i32 a = m.get(); m.put();",
        "use_i(a[0]);",
    );
    // A view reached through a stored `&mut`.
    kept(
        "struct HV { &i32 r; } struct HM { &mut HV v; } \
         impl HM { fn get(&mut self) -> &i32 { return self.v.r; } \
         fn put(&mut self, &i32 o) { self.v.r = o; } }",
        "var i32 x = 1; let i32 y = 2; var HV v = HV(r = @x); var HM m = HM(v = @v); \
         let &i32 a = m.get(); x = 5;",
        "use_i(a);",
    );
    // Two levels of references, a tuple and an array.
    kept(
        "struct HV { &&i32 r; } impl HV { fn get(&mut self) -> &i32 { return self.r; } }",
        "var i32 x = 1; let &i32 rx = @x; var HV v = HV(r = @rx); let &i32 a = v.get(); x = 5;",
        "use_i(a);",
    );
    kept(
        "struct HV { (i32, &i32) t; } impl HV { fn get(&mut self) -> (i32, &i32) { return self.t; } }",
        "var i32 x = 1; var HV v = HV(t = (1, @x)); let (i32, &i32) a = v.get(); x = 5;",
        "use_i(a.1);",
    );
    kept(
        "struct HV { [2]&i32 t; } impl HV { fn get(&mut self, usize i) -> &i32 { return self.t[i]; } }",
        "var i32 x = 1; let i32 y = 2; var HV v = HV(t = [@x, @y]); let &i32 a = v.get(0); x = 5;",
        "use_i(a);",
    );
}

/// Only a body shows that a result is a copy of a stored view.
#[test]
fn a_callee_without_a_body_keeps_the_holder_of_a_view_borrowed() {
    let src = format!(
        "{LEXER}fn main() {{ var Lex p = make(\"ab\"); \
         let str a = p.word(); let str b = p.word(); use_str(a); use_str(b); }}"
    );
    analyze_program(&mut built(&src), &TARGET).expect("accepted with the body");
    let errors = analyze_program(&mut without_body(&src, "Lex.word"), &TARGET)
        .expect_err("refused without it");
    assert!(
        errors.0[0]
            .kind
            .to_string()
            .starts_with("cannot borrow `p` exclusively"),
        "{errors}"
    );
}

// ── Arrays one expression gives the elements of ─────────────────────────────

/// The elements are evaluated one after the other, each kept while the
/// next is made: two `&mut` to one place conflict, as in `[@x, @x]`,
/// whether the array is used or not.
#[test]
fn elements_of_an_array_borrow_together() {
    for body in [
        "let [2]&mut i32 a = [@x repeat 2];",
        "let [2]&mut i32 a = [@x repeat 2]; a[0] = 1;",
        "let [2]&mut i32 a = [@x for usize n in 0 until 2];",
        "let [2]&mut i32 a = [@x for u8 b in bytes]; a[1] = 1;",
        "let [2]M a = [M(r = @x) repeat 2];",
        "let [2][1]&mut i32 a = [[@x repeat 1] repeat 2];",
        "var [2]&mut i32 a = [@y, @z]; a = [@x repeat 2];",
        "let &mut i32 m = @x; let [2]&mut i32 a = [m repeat 2];",
    ] {
        let src = format!(
            "struct M {{ &mut i32 r; }}\n{}",
            main_with(&format!(
                "var i32 x = 1; var i32 y = 1; var i32 z = 1; let [2]u8 bytes = [1, 2]; {body}"
            ))
        );
        for mode in [BorrowMode::Places, BorrowMode::Whole] {
            assert!(!accepted_in(&src, mode), "accepted in {mode:?}: {src}");
        }
    }
    rejects(
        &main_with("var i32 x = 1; let [2]&mut i32 a = [@x repeat 2]; a[0] = 1;"),
        "cannot borrow `x` exclusively (`&mut`) while it is already borrowed exclusively",
        &[
            "`x` is borrowed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn an_array_keeps_what_its_elements_borrow() {
    accepts(&main_with(
        "var i32 x = 1; let [2]&i32 a = [@x repeat 2]; read_i(a[1]); x = 2;",
    ));
    rejects(
        &main_with("var i32 x = 1; let [2]&i32 a = [@x repeat 2]; x = 2; read_i(a[1]);"),
        "cannot write `x` while it is borrowed",
        &[
            "`x` is borrowed here",
            "so it can't be written here",
            USED_AGAIN,
        ],
    );
    // An array made anew each time around a loop holds only its own.
    accepts(&main_with(
        "var i32 x = 1; for i32 k in 0 until 3 { \
         let [1]&mut i32 a = [@x repeat 1]; a[0] = k; read_i(sum1([@x repeat 1])); }",
    ));
    // The variable of the `for` ends with each element.
    rejects(
        &main_with("let [2]&i32 a = [@n for i32 n in 0 until 2]; read_i(a[0]);"),
        "a reference to `n` is used after its block ends; declare `n` outside the block to keep it",
        &[
            "`n` is borrowed here",
            "`n` ends with this block",
            "but the reference is used again here",
        ],
    );
    // References to the elements of an array that outlives it.
    accepts(&main_with(
        "let [2]i32 b = [1, 2]; let [2]&i32 a = [r for &i32 r in b]; read_i(a[0]);",
    ));
}

/// Assigning an array built in place is a write of it, and one built from
/// what it replaces reads it first.
#[test]
fn an_array_is_assigned_when_it_is_built() {
    accepts(&main_with(
        "var [2]i32 a = [1, 2]; let &[2]i32 r = @a; a = [r[0] repeat 2]; read_i(a[0]);",
    ));
    rejects(
        &main_with("var [2]i32 a = [1, 2]; let &i32 r = @a[0]; a = [3 repeat 2]; read_i(r);"),
        "cannot write `a` while `a[0]` is borrowed",
        &[
            "`a[0]` is borrowed here",
            "so `a` can't be written here",
            USED_AGAIN,
        ],
    );
    rejects(
        &main_with(
            "var [2]i32 a = [1, 2]; let &i32 r = @a[0]; \
             a = [n for i32 n in 0 until 2]; read_i(r);",
        ),
        "cannot write `a` while `a[0]` is borrowed",
        &[
            "`a[0]` is borrowed here",
            "so `a` can't be written here",
            USED_AGAIN,
        ],
    );
}

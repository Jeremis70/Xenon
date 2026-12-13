//! Tests for the borrow check: exclusive `&mut`, shared `&T`, reborrows,
//! two-phase receivers, places, control flow, calls, and references that
//! outlive what they refer to.
//!
//! Each case comes as a pair: a program the check accepts, and a close
//! one it rejects, with the full message and the labels of the error.

use xenonc::middle::mir::analysis::{AnalysisError, analyze_program};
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
    fn wrap_v(&i32 r) -> V { return V(r = r); }\n";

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

/// Asserts that the borrow check accepts `src`.
fn accepts(src: &str) {
    let mut program = built(src);
    if let Err(errors) = analyze_program(&mut program, &TARGET) {
        panic!("expected no error in\n{src}\nfound {errors}");
    }
}

/// The first error the analysis reports for `src`.
fn first_error(src: &str) -> AnalysisError {
    let mut program = built(src);
    let errors =
        analyze_program(&mut program, &TARGET).expect_err(&format!("expected an error in\n{src}"));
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
            "`a` is borrowed exclusively (`&mut`) here",
            "so it can't be borrowed exclusively here",
        ],
    );
}

#[test]
fn a_shared_reference_read_through_a_reference_keeps_only_its_own_loans() {
    // Copying a `&T` out through the loop's reference to `t` yields the
    // reference stored in `t`, which points into the caller's memory.
    accepts("fn f(([1]&i32,) t) -> &i32 { for &i32 x in t.0 { return x; } return t.0[0]; }");
    accepts("fn f([1]&i32 t) -> &i32 { let &[1]&i32 r = @t; return r[0]; }");
    // A `&mut` read the same way is a reborrow through that reference, so
    // it keeps the loan of `t`, which ends with the function.
    rejects(
        "fn f(([1]&mut i32,) t) -> &mut i32 { for &mut i32 x in t.0 { return x; } \
         return t.0[0]; }",
        "cannot return a reference to parameter `t`: it is passed by value and ends with the \
         function; take the parameter by reference",
        &["`t.0` is borrowed here", "and returned here"],
    );
}

#[test]
fn copying_a_shared_reference_copies_its_loan() {
    accepts("fn f(&i32 r) -> i32 { let &i32 s = r; let &i32 t = r; return s + t + r; }");
}

// ── Two-phase receivers ─────────────────────────────────────────────────────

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
            "`list` is borrowed here",
            "so it can't be borrowed exclusively here",
            USED_AGAIN,
        ],
    );
}

#[test]
fn only_receivers_are_two_phase() {
    rejects(
        "fn add(&mut List l, u32 v) { l.length += v; }\n\
         fn f() { var List list = List(items = [1, 2, 3, 4], length = 0); \
         add(@list, list.length); }",
        "cannot read `list.length` while `list` is borrowed exclusively (`&mut`)",
        &[
            "`list` is borrowed exclusively (`&mut`) here",
            "so `list.length` can't be read here",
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
fn array_elements_are_one_place() {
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
    // `last` is set again before it is used: the old loan is dead.
    accepts(&main_with(
        "var &mut i32 last = @y; var u32 k = 0; \
         while k < 2 { x = 1; last = @x; last = 2; k++; } last = 3;",
    ));
    rejects(
        &main_with(
            "var &mut i32 last = @y; var u32 k = 0; \
             while k < 2 { x = 1; last = 3; last = @x; k++; }",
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
        "cannot borrow `m` exclusively (`&mut`) while it is borrowed",
        &[
            "`m` is borrowed here",
            "so it can't be borrowed exclusively here",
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
            "so it can't be borrowed exclusively here",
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
        "cannot write `arr[_]` while `arr` is borrowed",
        &[
            "`arr` is borrowed here",
            "so `arr[_]` can't be written here",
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

#[test]
fn a_returned_reference_to_a_local_points_at_the_return() {
    rejects(
        "fn f() -> &i32 { let i32 x = 1; return @x; }",
        "cannot return a reference to `x`: it is a local variable and ends with the function; \
         return its value instead",
        &["`x` is borrowed here", "and returned here"],
    );
}

// ── `for` over an array ────────────────────────────────────────────────────────

#[test]
fn a_for_loop_borrows_its_array() {
    accepts(&main_with(
        "for v in a { x += v; } for u32 k in 0 until 4 { a[k] = 0; }",
    ));
    rejects(
        &main_with("for v in a { a[0] = v; }"),
        "cannot write `a[_]` while `a` is borrowed",
        &[
            "`a` is borrowed here, for the whole loop",
            "so `a[_]` can't be written here",
        ],
    );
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

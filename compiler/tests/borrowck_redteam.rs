//! Red-team cases for the borrow check: programs it once accepted though
//! they break its rule, now rejected. Two roots, each with several
//! programs:
//!
//! - **A store or load at the wrong path** (per-part loans only, the old
//!   whole-value mode rejected these): a reference made through another
//!   reference (`@ps.v`) carried the loan of what that reference points to
//!   (`s2`) as if it pointed there exactly, so a write through `r.r` was
//!   recorded at field 0 of `s2`, `s2.w`, not at `s2.v.r`. It now carries
//!   that loan's deep twin, which says only that it points somewhere in
//!   `s2`.
//! - **A reference two levels behind an argument** (both modes): a callee
//!   storing through `cc.cur` with `cc: &mut &mut C`, or through `h.c.cur`
//!   with `h: &mut H`, had its store recorded in what the argument's own
//!   loans point into, `pc` or `hh`, not in the `C` behind it. What a call
//!   stores, and where, and what its result carries, are now deep loans:
//!   stored at the root of what they borrow and behind the `&mut`
//!   references there.
//!
//! A third root, also closed: a deep store found the loan of a parameter
//! passed by value that holds a `&mut` (`H h` with `&mut C c`, `[1]&mut
//! C a`) and did not follow it, as only a `&mut` parameter's loan counted
//! as one written through.
//!
//! A fourth, found with the views a callee moves within one argument: the
//! summary of an exported function said a parameter's own views come from
//! behind it, which is false of a parameter passed by value.
//!
//! A fifth: a `&mut` a call had returned counted as still reserved for that
//! call when it was only reached through a reference to it.

use xenonc::middle::mir::analysis::{BorrowMode, analyze_program_with_mode};
use xenonc::middle::mir::{MirProgram, build_mir};
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::check_program;
use xenonc::{frontend::lexer::lex, frontend::parser::Parser};

const TARGET: TargetSpec = TargetSpec::new(64);

const PRELUDE: &str = "struct V { &i32 r; }\n\
    struct M { &mut i32 r; }\n\
    struct C { &i32 cur; }\n\
    struct S2 { V w; V v; }\n\
    fn use_v(V v) {}\n\
    fn use_i(i32 v) {}\n\
    fn cond() -> bool { return true; }\n";

fn built(src: &str) -> MirProgram {
    built_exporting(src, None)
}

/// `src`, with the function `exported` as another package would see it: by
/// its signature alone.
fn built_exporting(src: &str, exported: Option<&str>) -> MirProgram {
    let src = format!("{PRELUDE}{src}");
    let tokens = lex(&src).expect("lexing should succeed");
    let ast = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let mut thir = check_program(&ast, &TARGET)
        .unwrap_or_else(|error| panic!("type checking should succeed: {error:?}\n{src}"));
    if let Some(name) = exported {
        let mut functions = thir.functions.iter_mut();
        let function = functions.find(|function| function.name == name);
        function.expect("the exported function").is_exported = true;
    }
    build_mir(&thir).expect("MIR construction should succeed")
}

/// Asserts that the borrow check rejects `src` with an error whose
/// message contains `needle`, in both modes: the fixes for these holes
/// are shared by the old whole-value mode, so it must report it too.
fn rejects(src: &str, needle: &str) {
    rejects_exporting(src, None, needle);
}

/// [`rejects`], with the function `exported` seen by its signature alone.
fn rejects_exporting(src: &str, exported: Option<&str>, needle: &str) {
    for mode in [BorrowMode::Places, BorrowMode::Whole] {
        let mut program = built_exporting(src, exported);
        let errors = match analyze_program_with_mode(&mut program, &TARGET, mode) {
            Ok(()) => {
                panic!("accepted in {mode:?}, expected an error containing `{needle}`\n{src}")
            }
            Err(errors) => errors,
        };
        assert!(
            errors
                .0
                .iter()
                .any(|error| error.kind.to_string().contains(needle)),
            "no error in {mode:?} contains `{needle}`: {errors}\n{src}"
        );
    }
}

/// `body` as the body of the entry function.
fn main_with(items: &str, body: &str) -> String {
    format!("{items}\n#[entry]\nfn main() -> u8 {{ {body} return 0; }}")
}

// ── A store or load through a reference made through another one ─────────────

/// `r` points to `s2.v`; the store of `@x` into `r.r` is recorded at
/// `s2.w`, so writing `x` is allowed while `s2.v.r` still refers to it.
#[test]
fn store_through_a_reference_made_through_another() {
    rejects(
        &main_with(
            "",
            "var i32 x = 1; var i32 y = 2; var i32 z = 3; \
             var S2 s2 = S2(w = V(r = @z), v = V(r = @y)); \
             var &mut S2 ps = @s2; \
             let &mut V r = @ps.v; \
             r.r = @x; \
             x = 5; \
             use_v(s2.v);",
        ),
        "cannot write `x`",
    );
}

/// The same with a local whose block ends: `s2.v.r` dangles.
#[test]
fn store_through_a_reference_made_through_another_dangles() {
    rejects(
        &main_with(
            "",
            "var i32 y = 2; var i32 z = 3; \
             var S2 s2 = S2(w = V(r = @z), v = V(r = @y)); \
             var &mut S2 ps = @s2; \
             if cond() { let i32 inner = 4; let &mut V r = @ps.v; r.r = @inner; } \
             use_v(s2.v);",
        ),
        "`inner` is used after its block ends",
    );
}

/// A `&mut` stored the same way: `x` is read while `s.m.r`, a `&mut` to
/// it, is used again.
#[test]
fn mut_stored_through_a_reference_made_through_another() {
    rejects(
        &main_with(
            "struct PM { i32 k; M m; }",
            "var i32 x = 1; var i32 y = 2; \
             var PM s = PM(k = 0, m = M(r = @y)); \
             var &mut PM ps = @s; \
             let &mut M r = @ps.m; \
             r.r = @x; \
             let i32 seen = x; \
             s.m.r = 7; \
             use_i(seen);",
        ),
        "cannot read `x`",
    );
}

/// A nested field: the store is recorded at `o.w`, not `o.inn.v.r`.
#[test]
fn store_through_a_reference_to_a_nested_field() {
    rejects(
        &main_with(
            "struct In { i32 pad; V v; } struct Out { V w; In inn; }",
            "var i32 x = 1; var i32 y = 2; var i32 z = 3; \
             var Out o = Out(w = V(r = @z), inn = In(pad = 0, v = V(r = @y))); \
             var &mut Out po = @o; \
             let &mut V r = @po.inn.v; \
             r.r = @x; \
             x = 5; \
             use_v(o.inn.v);",
        ),
        "cannot write `x`",
    );
}

/// A call result carrying a loan of all of `s2`, as `ps` is assigned
/// twice and its loans are not narrowed: the store lands at `s2.w`.
#[test]
fn store_through_a_call_result_carrying_a_whole_loan() {
    rejects(
        &main_with(
            "fn get_v(&mut S2 s) -> &mut V { return @s.v; }",
            "var i32 x = 1; var i32 y = 2; var i32 z = 3; \
             var S2 s2 = S2(w = V(r = @z), v = V(r = @y)); \
             var &mut S2 ps = @s2; \
             if cond() { ps = @s2; } \
             let &mut V r = get_v(ps); \
             r.r = @x; \
             x = 5; \
             use_v(s2.v);",
        ),
        "cannot write `x`",
    );
}

/// The load side: `q = r.r` reads what `s2.w` carries, the loan on `z`,
/// not the one on `y` that `s2.v.r` holds.
#[test]
fn load_through_a_reference_made_through_another() {
    rejects(
        &main_with(
            "",
            "var i32 x = 1; var i32 y = 2; var i32 z = 3; \
             var S2 s2 = S2(w = V(r = @z), v = V(r = @y)); \
             var &mut S2 ps = @s2; \
             let &mut V r = @ps.v; \
             let &i32 q = r.r; \
             y = 5; \
             use_i(q);",
        ),
        "cannot write `y`",
    );
}

/// The same through `&` only: the most ordinary way to write it.
#[test]
fn load_through_a_shared_reference_made_through_another() {
    rejects(
        &main_with(
            "",
            "var i32 y = 2; var i32 z = 3; \
             var S2 s2 = S2(w = V(r = @z), v = V(r = @y)); \
             let &S2 ps = @s2; \
             let &V r = @ps.v; \
             let &i32 q = r.r; \
             y = 5; \
             use_i(q);",
        ),
        "cannot write `y`",
    );
}

// ── A reference two levels behind an argument ──────────────────────────────────

/// `link` stores `@x` into `cobj.cur`, behind `pc`; the caller records it
/// in `pc`, dead after the call.
#[test]
fn callee_stores_behind_a_reference_to_a_reference() {
    rejects(
        &main_with(
            "fn link(&mut &mut C cc, &i32 r) { cc.cur = r; }",
            "var i32 x = 1; var i32 y = 2; \
             var C cobj = C(cur = @y); \
             var &mut C pc = @cobj; \
             link(@pc, @x); \
             x = 5; \
             use_i(cobj.cur);",
        ),
        "cannot write `x`",
    );
}

/// The same through a struct field: recorded in `hh`, not `cobj`.
#[test]
fn callee_stores_behind_a_reference_field() {
    rejects(
        &main_with(
            "struct H { &mut C c; } fn link(&mut H h, &i32 r) { h.c.cur = r; }",
            "var i32 x = 1; var i32 y = 2; \
             var C cobj = C(cur = @y); \
             var H hh = H(c = @cobj); \
             link(@hh, @x); \
             x = 5; \
             use_i(cobj.cur);",
        ),
        "cannot write `x`",
    );
}

/// `cobj.cur` is left pointing to `inner` after its block.
#[test]
fn callee_stores_a_block_local_behind_a_reference_to_a_reference() {
    rejects(
        &main_with(
            "fn link(&mut &mut C cc, &i32 r) { cc.cur = r; }",
            "var i32 y = 2; \
             var C cobj = C(cur = @y); \
             if y > 0 { let i32 inner = 3; var &mut C pc = @cobj; link(@pc, @inner); } \
             use_i(cobj.cur);",
        ),
        "`inner` is used after its block ends",
    );
}

/// A local escapes into the caller's `C` through `out`.
#[test]
fn callee_stores_a_local_into_the_caller_two_levels_down() {
    rejects(
        &main_with(
            "fn link(&mut &mut C cc, &i32 r) { cc.cur = r; } \
             fn g(&mut C out) { let i32 local = 1; var &mut C pc = out; link(@pc, @local); }",
            "",
        ),
        "`local` is a local variable and ends with the function",
    );
}

/// A `&mut` to `x` stored in `cobj.cur`: `x` is read while it is used.
#[test]
fn callee_stores_a_mut_behind_a_reference_to_a_reference() {
    rejects(
        &main_with(
            "fn link(&mut &mut M cc, &mut i32 r) { cc.r = r; }",
            "var i32 x = 1; var i32 y = 2; \
             var M cobj = M(r = @y); \
             var &mut M pc = @cobj; \
             link(@pc, @x); \
             let i32 seen = x; \
             cobj.r = 7; \
             use_i(seen);",
        ),
        "cannot read `x`",
    );
}

/// A result two levels behind its argument carries only the loan of `ps`:
/// the store through it is recorded in `ps`, not `s2`.
#[test]
fn store_through_a_result_two_levels_behind_its_argument() {
    rejects(
        &main_with(
            "fn get_v(&mut &mut S2 pp) -> &mut V { return @pp.v; }",
            "var i32 x = 1; var i32 y = 2; var i32 z = 3; \
             var S2 s2 = S2(w = V(r = @z), v = V(r = @y)); \
             var &mut S2 ps = @s2; \
             let &mut V r = get_v(@ps); \
             r.r = @x; \
             x = 5; \
             use_v(s2.v);",
        ),
        "cannot write `x`",
    );
}

// ── A `&mut` behind a parameter passed by value (closed) ───────────────────────
//
// `Cx::memories`, when writing, follows a reference stored in memory only if
// it can write through it (`writes_through`). For a parameter loan, that
// asked whether the parameter's own type was `&mut`, so the loan of a
// parameter passed by value holding a `&mut` (`H h` with `&mut C c`,
// `[1]&mut C a`) was skipped: a deep store reaching memory that held it
// (`pc = h.c`, then a store behind `pc`) was never recorded in the caller's
// memory, nor seen by the escape check at `return` or the callee's summary
// (`stores_into`). Both modes accepted these. `writes_through` now asks
// whether the parameter's type holds a `&mut` anywhere.

/// `link` stores `@x` behind `pc`, which holds `h.c`, the caller's `cobj`:
/// `f`'s summary says it stores nothing, so `x` is written while
/// `cobj.cur` still refers to it.
#[test]
fn callee_stores_behind_a_by_value_parameter() {
    rejects(
        &main_with(
            "struct H { &mut C c; i32 k; } \
             fn link(&mut &mut C cc, &i32 r) { cc.cur = r; } \
             fn f(H h, &i32 r) { var &mut C pc = h.c; link(@pc, r); }",
            "var i32 x = 1; var i32 y = 2; \
             var C cobj = C(cur = @y); \
             f(H(c = @cobj, k = 0), @x); \
             x = 5; \
             use_i(cobj.cur);",
        ),
        "cannot write `x`",
    );
}

/// The same through an array passed by value: `a[0]` is the caller's
/// `cobj`.
#[test]
fn callee_stores_behind_a_by_value_array_parameter() {
    rejects(
        &main_with(
            "fn link(&mut &mut C cc, &i32 r) { cc.cur = r; } \
             fn f([1]&mut C a, &i32 r) { var &mut C pc = a[0]; link(@pc, r); }",
            "var i32 x = 1; var i32 y = 2; \
             var C cobj = C(cur = @y); \
             f([@cobj], @x); \
             x = 5; \
             use_i(cobj.cur);",
        ),
        "cannot write `x`",
    );
}

/// The same with a local of `f`: the caller's `cobj.cur` is left pointing
/// to `local` after `f` returns.
#[test]
fn callee_stores_a_local_behind_a_by_value_parameter() {
    rejects(
        &main_with(
            "struct H { &mut C c; i32 k; } \
             fn link(&mut &mut C cc, &i32 r) { cc.cur = r; } \
             fn f(H h) { let i32 local = 1; var &mut C pc = h.c; link(@pc, @local); }",
            "",
        ),
        "`local` is a local variable and ends with the function",
    );
}

/// Without a store in a callee: `q`, the result of `getc`, points behind
/// `w.pc`, which holds `h.c`. The store through `q` goes to the root of
/// `w` and behind the `&mut` there, but not behind the parameter loan of
/// `h` it finds, so `local` escapes into the caller's `C`.
#[test]
fn store_through_a_result_behind_a_by_value_parameter() {
    rejects(
        &main_with(
            "struct H { &mut C c; i32 k; } \
             struct PC { &mut C pc; i32 k; } \
             fn getc(&mut PC w) -> &mut C { return w.pc; } \
             fn f(H h) { let i32 local = 3; var PC w = PC(pc = h.c, k = 0); \
             let &mut C q = getc(@w); q.cur = @local; }",
            "",
        ),
        "`local` is a local variable and ends with the function",
    );
}

// ── Views moved within one argument ──────────────────────────────────────────

/// `put` stores `h.t`, held by the argument itself and not behind it, in
/// the `C` that `h.m` refers to. Exported, only its signature says so.
#[test]
fn exported_callee_moves_a_view_out_of_a_by_value_parameter() {
    for (items, call) in [
        (
            "struct H { &mut C m; &i32 t; } fn put(H h) { h.m.cur = h.t; }",
            "put(H(m = @i, t = @x));",
        ),
        (
            "fn put((&mut C, &i32) h) { h.0.cur = h.1; }",
            "put((@i, @x));",
        ),
    ] {
        let src = main_with(
            items,
            &format!(
                "let i32 y = 2; var C i = C(cur = @y); var i32 x = 1; \
                 {call} x = 9; use_i(i.cur);"
            ),
        );
        rejects(&src, "cannot write `x`");
        rejects_exporting(&src, Some("put"), "cannot write `x`");
    }
}

/// The result of `f` is the `&i32` behind `p.x`, not one of the fields of
/// `p` that lie at the same path.
#[test]
fn a_view_behind_a_copied_view_keeps_its_loan() {
    for (items, fields) in [
        (
            "struct A { &i32 r; &i32 s; } struct N { &A x; A o; } \
             fn f(&N p) -> &i32 { let N v = p; return v.x.s; }",
            "let A a = A(r = @y, s = @x); let N n = N(x = @a, o = A(r = @y, s = @y));",
        ),
        (
            "struct A { &i32 r; &i32 s; } struct Q { A pad; &i32 t; } struct N { &Q c; A g; } \
             fn f(&N p) -> &i32 { let N v = p; return v.c.t; }",
            "let Q q = Q(pad = A(r = @y, s = @y), t = @x); \
             let N n = N(c = @q, g = A(r = @y, s = @y));",
        ),
    ] {
        rejects(
            &main_with(
                items,
                &format!(
                    "var i32 x = 1; let i32 y = 2; {fields} \
                     let &i32 r = f(@n); x = 9; use_i(r);"
                ),
            ),
            "cannot write `x`",
        );
    }
}

/// `q.m` may be any reference stored in `k`, `@v.n` among them, so `v` is
/// also recorded as stored in `v.n`, an `i32`. That added a longer path to
/// `v` each time around the loop, and the check never ended.
#[test]
fn storing_a_value_in_a_loop_ends() {
    let src = main_with(
        "struct A { &i32 r; i32 n; } struct K { &mut A m; &i32 t; } \
         fn id(&mut K p) -> &mut K { return p; }",
        "let i32 x = 1; var A a = A(r = @x, n = 0); let A v = A(r = @x, n = 5); \
         var K k = K(m = @a, t = @v.n); let &mut K q = id(@k); \
         for i32 i in 0 until 2 { q.m = v; } \
         use_i(a.n);",
    );
    for mode in [BorrowMode::Places, BorrowMode::Whole] {
        let checked = analyze_program_with_mode(&mut built(&src), &TARGET, mode);
        assert!(checked.is_ok(), "rejected in {mode:?}: {checked:?}");
    }
}

// ── A `&mut` made by a call, reached through a reference to it ───────────────

/// The `&mut` a call takes of its argument is reserved until the call, and
/// allows reads until then. `w` holds that borrow after the call; found
/// only through `@w`, it still counted as reserved, so the callee got a
/// `&mut` and a `&` to `v` at once.
#[test]
fn a_mut_returned_by_a_call_is_exclusive_behind_a_reference() {
    let items = "struct Q { i32 k; } struct W { &mut Q q; } \
                 fn same(&mut Q p) -> &mut Q { return p; } \
                 fn both(&mut &mut Q p, &Q o) { p.k = 9; use_i(o.k); } \
                 fn held(&mut W p, &Q o) { p.q.k = 9; use_i(o.k); }";
    for body in [
        "var &mut Q w = same(@v); both(@w, @v);",
        "var &mut Q w = same(@v); let &Q o = @v; both(@w, o);",
        "var W w = W(q = same(@v)); held(@w, @v);",
        "var &mut Q w = same(@v); let &mut &mut Q ww = @w; let &Q o = @v; \
         ww.k = 9; use_i(o.k);",
        "var &mut Q w = same(@v); let &mut &mut Q ww = @w; let i32 k = v.k; ww.k = k;",
    ] {
        let src = main_with(items, &format!("var Q v = Q(k = 1); {body}"));
        rejects(&src, "borrowed exclusively (`&mut`)");
    }
}

// ── What an exported function may store, and where ──────────────────────────

/// By its signature, `f` may move the `&mut` stored in `m` within what `r`
/// reaches: `m`, and the `i32` or elements `m` points to. Those hold no
/// reference, so they were not given the loan of themselves that made any
/// read of them an error once `m` was gone.
#[test]
fn a_call_stores_nothing_where_no_reference_fits() {
    for (param, body) in [
        (
            "&mut &mut i32",
            "var &mut i32 m = @x; f(@m); use_i(x); x = x + 1;",
        ),
        (
            "&mut &mut i32",
            "var &mut i32 m = @x; f(@m); let &mut i32 n = @x; n = 3; use_i(x);",
        ),
        ("&mut M", "var M m = M(r = @x); f(@m); use_i(x);"),
        (
            "&mut []mut i32",
            "var [3]i32 a = [1, 2, 3]; var []mut i32 m = @a; f(@m); a[0] = 5; use_i(a[0]);",
        ),
    ] {
        let src = main_with(
            &format!("fn f({param} r) {{}}"),
            &format!("var i32 x = 1; {body}"),
        );
        for mode in [BorrowMode::Places, BorrowMode::Whole] {
            let mut program = built_exporting(&src, Some("f"));
            let checked = analyze_program_with_mode(&mut program, &TARGET, mode);
            assert!(checked.is_ok(), "rejected in {mode:?}: {checked:?}\n{src}");
        }
    }
}

/// Where a reference fits, what `f` may store there is still counted: from
/// another argument, from the same one, and from one passed by value.
#[test]
fn a_call_stores_wherever_a_reference_fits() {
    for (param, body) in [
        (
            "&mut &i32 r, &i32 s",
            "var &i32 v = @y; f(@v, @x); x = 5; use_i(v);",
        ),
        (
            "&mut &mut i32 r, &mut i32 s",
            "var &mut i32 v = @y; f(@v, @x); x = 5; use_i(v);",
        ),
        (
            "&mut S2 r",
            "var S2 s = S2(w = V(r = @y), v = V(r = @x)); f(@s); s.v.r = @y; x = 5; use_v(s.w);",
        ),
        (
            "&mut &mut C r, &i32 s",
            "var C c = C(cur = @y); var &mut C v = @c; f(@v, @x); x = 5; use_i(c.cur);",
        ),
        // A reference in a struct, in an array, in a tuple.
        (
            "&mut &mut ([2]V, i32) r, &i32 s",
            "var ([2]V, i32) p = ([V(r = @y), V(r = @y)], 1); var &mut ([2]V, i32) v = @p; \
             f(@v, @x); x = 5; use_v(p.0[1]);",
        ),
        (
            "(&mut &i32, &i32) r",
            "var &i32 v = @y; f((@v, @x)); x = 5; use_i(v);",
        ),
    ] {
        let src = main_with(
            &format!("fn f({param}) {{}}"),
            &format!("var i32 x = 1; var i32 y = 2; {body}"),
        );
        rejects_exporting(&src, Some("f"), "cannot write `x`");
    }
}

/// Every type that holds a reference, passed in every way that lets an
/// exported `f` store into it: `f` may keep `@x` there, and the write of `x`
/// is what the error is about. Given something else instead of `@x`, the
/// same program has no error about `x`.
#[test]
fn an_exported_call_may_store_into_every_type_that_holds_a_reference() {
    // Declarations, the type, a value of it holding `@y` and `@z`, and a
    // read of a reference in `v`. `REF` is the reference's type.
    let types = [
        ("", "REF", "@y", "v"),
        ("", "H", "H(r = @y)", "v.r"),
        ("", "(i32, REF)", "(1, @y)", "v.1"),
        ("", "[2]REF", "[@y, @z]", "v[1]"),
        ("var [2]REF a = [@y, @z];", "[]mut REF", "@a", "v[1]"),
        ("", "N", "N(k = 1, h = H(r = @y))", "v.h.r"),
        ("", "[2]H", "[H(r = @y), H(r = @z)]", "v[1].r"),
        ("", "([2]H, i32)", "([H(r = @y), H(r = @z)], 1)", "v.0[1].r"),
        (
            "",
            "[2](i32, [1]REF)",
            "[(1, [@y]), (2, [@z])]",
            "v[1].1[0]",
        ),
        (
            "var [1]H a = [H(r = @y)];",
            "(i32, []mut H)",
            "(1, @a)",
            "v.1[0].r",
        ),
    ];
    // The parameters of `f`, what comes before the call, and its arguments.
    // `T` is the type, `S` and `ARG` those of the other argument.
    let ways = [
        ("&mut T p, S s", "", "@v, ARG"),
        ("&mut &mut T p, S s", "var &mut T m = @v;", "@m, ARG"),
        ("(&mut T, S) p", "", "(@v, ARG)"),
        ("(i32, &mut T) p, S s", "", "(1, @v), ARG"),
        ("[1]&mut T p, S s", "", "[@v], ARG"),
        ("[1]&mut &mut T p, S s", "var &mut T m = @v;", "[@m], ARG"),
    ];
    for reference in ["&i32", "&mut i32"] {
        for (before, ty, value, read) in types {
            for (params, setup, args) in ways {
                let program = |other: &str, arg: &str| {
                    let items = format!(
                        "struct H {{ REF r; }} struct N {{ i32 k; H h; }} fn f({params}) {{}}"
                    );
                    let body = format!(
                        "var i32 x = 1; var i32 y = 2; var i32 z = 3; var i32 w = 4; {before} \
                         var T v = {value}; {setup} f({args}); x = 5; use_i({read});"
                    );
                    main_with(&items, &body)
                        .replace("(S s", "(OTHER s")
                        .replace(", S", ", OTHER")
                        .replace("ARG", arg)
                        .replace("&mut T", &format!("&mut {ty}"))
                        .replace("var T", &format!("var {ty}"))
                        .replace("OTHER", other)
                        .replace("REF", reference)
                };
                for mode in [BorrowMode::Places, BorrowMode::Whole] {
                    let errors = |src: &str| {
                        let mut program = built_exporting(src, Some("f"));
                        match analyze_program_with_mode(&mut program, &TARGET, mode) {
                            Ok(()) => Vec::new(),
                            Err(errors) => errors
                                .0
                                .iter()
                                .map(|error| error.kind.to_string())
                                .collect(),
                        }
                    };
                    // Passed in anything but a plain `&mut`, `v` counts as
                    // borrowed by itself: a known false positive, see the
                    // roadmap. Any other error is about `x`.
                    let about_x = |src: &str| {
                        let mut errors = errors(src);
                        if !params.starts_with("&mut T") {
                            errors.retain(|error| !error.starts_with("cannot read `v"));
                        }
                        errors
                    };
                    let src = program(reference, "@x");
                    let borrowed = if reference == "&i32" {
                        "cannot write `x` while it is borrowed"
                    } else {
                        "cannot write `x` while it is borrowed exclusively (`&mut`)"
                    };
                    assert_eq!(about_x(&src), [borrowed], "{mode:?}: {src}");
                    // Another variable, and the value of `x`.
                    for (other, arg) in [(reference, "@w"), ("i32", "x")] {
                        let src = program(other, arg);
                        assert_eq!(about_x(&src), [""; 0], "{mode:?}: {src}");
                    }
                }
            }
        }
    }
}

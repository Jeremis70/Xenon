//! Red-team cases for the borrow check: programs it accepts today that
//! break its rule. Each test is ignored and asserts the rejection that a
//! sound check must report; remove `#[ignore]` once the hole is closed.
//!
//! Two roots, each with several programs:
//!
//! - **A store lands at the wrong path** (per-part loans only, the old
//!   whole-value mode rejects these): a reference made through another
//!   reference (`@ps.v`) carries the loan of the whole of what that
//!   reference points to (`s2`). `Cx::store` and `Cx::load` in
//!   `holds.rs` add the path below the reference (`.r`) to the root of
//!   that loan's target, so a write through `r.r` is recorded at `s2.r`,
//!   that is field 0 of `s2`, `s2.w`, not at `s2.v.r`. Reading `s2.v`
//!   afterwards does not see the loan.
//! - **A reference two levels behind an argument** (both modes): a callee
//!   that stores through `cc.cur` with `cc: &mut &mut C`, or through
//!   `h.c.cur` with `h: &mut H`, records the store in its summary as
//!   `stores_into`, and `Cx::call` adds the stored loans to what the
//!   argument's own loans point into: the local `pc` or `hh`, not the `C`
//!   behind it. Once `pc` is dead the loan is gone. A result two levels
//!   behind an argument, written through, misplaces the store the same way.

use xenonc::middle::mir::analysis::{BorrowMode, analyze_program, analyze_program_with_mode};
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
    let src = format!("{PRELUDE}{src}");
    let tokens = lex(&src).expect("lexing should succeed");
    let ast = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let thir = check_program(&ast, &TARGET)
        .unwrap_or_else(|error| panic!("type checking should succeed: {error:?}\n{src}"));
    build_mir(&thir).expect("MIR construction should succeed")
}

/// Asserts that the borrow check rejects `src` with an error whose
/// message contains `needle`.
fn rejects(src: &str, needle: &str) {
    let mut program = built(src);
    let errors = match analyze_program(&mut program, &TARGET) {
        Ok(()) => panic!("accepted, expected an error containing `{needle}`\n{src}"),
        Err(errors) => errors,
    };
    assert!(
        errors
            .0
            .iter()
            .any(|error| error.kind.to_string().contains(needle)),
        "no error contains `{needle}`: {errors}\n{src}"
    );
}

/// As `rejects`, for a hole the old whole-value mode does not have:
/// that mode must reject `src` too, or the precise check would accept
/// more than it for a reason other than precision.
fn rejects_as_old_mode_does(src: &str, needle: &str) {
    let mut old = built(src);
    assert!(
        analyze_program_with_mode(&mut old, &TARGET, BorrowMode::Whole).is_err(),
        "the old mode should reject\n{src}"
    );
    rejects(src, needle);
}

/// `body` as the body of the entry function.
fn main_with(items: &str, body: &str) -> String {
    format!("{items}\n#[entry]\nfn main() -> u8 {{ {body} return 0; }}")
}

// ── A store or load through a reference made through another one ─────────────

/// `r` points to `s2.v`; the store of `@x` into `r.r` is recorded at
/// `s2.w`, so writing `x` is allowed while `s2.v.r` still refers to it.
#[test]
#[ignore = "hole: a store through `@ps.v` lands at the wrong field"]
fn store_through_a_reference_made_through_another() {
    rejects_as_old_mode_does(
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
#[ignore = "hole: a store through `@ps.v` lands at the wrong field"]
fn store_through_a_reference_made_through_another_dangles() {
    rejects_as_old_mode_does(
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
#[ignore = "hole: a store through `@ps.m` lands at the wrong field"]
fn mut_stored_through_a_reference_made_through_another() {
    rejects_as_old_mode_does(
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
#[ignore = "hole: a store through `@po.inn.v` lands at the wrong field"]
fn store_through_a_reference_to_a_nested_field() {
    rejects_as_old_mode_does(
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
#[ignore = "hole: a store through a call result lands at the wrong field"]
fn store_through_a_call_result_carrying_a_whole_loan() {
    rejects_as_old_mode_does(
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
#[ignore = "hole: a load through `@ps.v` reads the wrong field"]
fn load_through_a_reference_made_through_another() {
    rejects_as_old_mode_does(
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
#[ignore = "hole: a load through `@ps.v` reads the wrong field"]
fn load_through_a_shared_reference_made_through_another() {
    rejects_as_old_mode_does(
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
#[ignore = "hole: a store two levels behind an argument is recorded one level up"]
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
#[ignore = "hole: a store two levels behind an argument is recorded one level up"]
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
#[ignore = "hole: a store two levels behind an argument is recorded one level up"]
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
#[ignore = "hole: a store two levels behind an argument is recorded one level up"]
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
#[ignore = "hole: a store two levels behind an argument is recorded one level up"]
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
#[ignore = "hole: a store through a result two levels behind its argument is recorded one level up"]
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

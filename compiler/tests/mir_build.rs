//! Tests for MIR construction: THIR to built MIR.

use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;
use xenonc::index::Idx;
use xenonc::loader::{StdLocator, load_program, std_exports};
use xenonc::middle::ids::DefId;
use xenonc::middle::mir::pretty::mir_program_to_string;
use xenonc::middle::mir::{MirPhase, MirProgram, TerminatorKind, build_mir, verify_program};
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::{check_modules, check_program};
use xenonc::source::SourceMap;

const TARGET: TargetSpec = TargetSpec::new(64);

#[test]
fn array_equality_mir_size_is_independent_of_length() {
    for length in [4, 1024, u32::MAX] {
        let program = build(&format!(
            "fn equal(&[{length}]u8 a, &[{length}]u8 b)->bool {{ return a == b; }}"
        ));
        let body = program.bodies().next().expect("comparison body");
        let statements: usize = body
            .basic_blocks()
            .iter()
            .map(|block| block.statements.len())
            .sum();
        assert!(
            statements < 40,
            "length {length} generated {statements} MIR statements"
        );
        assert!(
            body.basic_blocks().len() < 12,
            "comparison should use a bounded CFG"
        );
    }
}

/// Runs the front end and type checking on `src`, then builds and verifies
/// its MIR.
fn build(src: &str) -> MirProgram {
    let tokens = lex(src).expect("lexing should succeed");
    let program = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let thir = check_program(&program, &TARGET).expect("type checking should succeed");
    let mir = build_mir(&thir).expect("MIR construction should succeed");
    if let Err(errors) = verify_program(&mir, &TARGET) {
        panic!(
            "built MIR fails verification:\n{errors}\n{}",
            mir_program_to_string(&mir)
        );
    }
    mir
}

/// The MIR dump of `src`.
fn mir(src: &str) -> String {
    mir_program_to_string(&build(src))
}

/// Asserts that `needles` appear in `dump` in this order.
#[track_caller]
fn assert_in_order(dump: &str, needles: &[&str]) {
    let mut rest = dump;
    for needle in needles {
        match rest.find(needle) {
            Some(at) => rest = &rest[at + needle.len()..],
            None => panic!("`{needle}` not found (in order) in:\n{dump}"),
        }
    }
}

// ── Whole programs ────────────────────────────────────────────────────────────

#[test]
fn example_program_builds_and_verifies() {
    // `tests/main.xe` imports std, so it is loaded like `xenonc` loads it.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut std = StdLocator::new(vec![(root.join("library"), "this checkout")]);
    let mut sources = SourceMap::default();
    let tree = load_program(&root.join("tests/main.xe"), &mut std, false, &mut sources)
        .expect("tests/main.xe loads");
    let thir = check_modules(&tree, &std_exports(&mut std), &TARGET)
        .expect("tests/main.xe type-checks")
        .program;
    let program = build_mir(&thir).expect("MIR construction should succeed");
    if let Err(errors) = verify_program(&program, &TARGET) {
        panic!("{errors}\n{}", mir_program_to_string(&program));
    }
    // The entry file comes first: its three free functions, the entry
    // point first, then the members of `impl Rect`: one property getter
    // and three functions. Then std's.
    assert_eq!(program.entry(), Some(DefId::new(0)));
    let names: Vec<String> = program
        .bodies()
        .map(|body| program.fn_name(body.def_id()))
        .collect();
    assert!(names.len() > 7, "{names:?}");
    assert!(program.bodies().all(|body| body.phase() == MirPhase::Built));
}

#[test]
fn def_ids_and_signatures_match_thir() {
    let program = build("fn a(i32 x, bool y)->u8 { return 1; } fn b()->i64 { return 2; }");
    let a = program.decl(DefId::new(0)).expect("`a` is declared");
    let b = program.decl(DefId::new(1)).expect("`b` is declared");
    assert_eq!(a.name, "a");
    assert_eq!(a.sig.inputs.len(), 2);
    assert_eq!(b.name, "b");
    assert_eq!(program.entry(), None);
}

#[test]
fn every_construct_builds_verified_mir() {
    // `build` verifies each program.
    for src in [
        "fn f(i32 a)->i32 { return -a; }",
        "fn f(u8 a)->u8 { return ~a >> 1 << 2; }",
        "fn f(bool a, bool b)->bool { return not (a xor b) or a and b; }",
        "fn f(f64 a)->f64 { var f64 b = a / 2.0; b -= 1.0; return b * a; }",
        "fn f(i32 a, i64 b)->bool { return a < b; }",
        "fn f(i32 a, u32 b)->bool { return a != b; }",
        "fn f(*mut i32 p)->i32 { *p = *p % 3; return *p; }",
        "fn f(&mut i32 r)->i32 { r *= 2; r++; return r; }",
        "fn f()->i32 { let i32 x = 1; let &i32 r = @x; let *i32 p = @x; return r + *p; }",
        "fn f(i32 a)->i32 { return 1 if a > 0 else 2 if a < 0 else 0; }",
        "fn f(i32 n)->i32 { var i32 a = n; if a > 0 { a = 1; } else if a < 0 { a = 2; } return a; }",
        "fn f(i32 n)->i32 { var i32 a = n; while a > 0 { a--; } return a; }",
        "fn f(i32 n)->i32 { var i32 a = n; until a == 0 { a--; } return a; }",
        "fn f(i32 n)->i32 { var i32 a = n; do { a--; } while a > 0 return a; }",
        "fn f(i32 n)->i32 { var i32 a = n; do { a--; } until a < 0 return a; }",
        "fn f(i32 n)->i32 { var i32 a = n; o: loop { loop { if a > 9 { break o; } a++; continue o; } } return a; }",
        "fn f(bool c)->i32 { o: for u8 i in 0 to 3 { repeat 2 { continue o if c; break o; } } return 0; }",
        "fn f(i32 n)->i32 { var i32 a = n; loop { if a > 3 { break; } a++; continue; } return a; }",
        "fn f()->i32 r { r = 5; return r; }",
        "fn f(i32 n)->i32 { return 1 if n < 2 else n * f(n - 1); }",
        "fn f()->usize { let usize x = 3; let isize y = -1; return x; }",
    ] {
        build(src);
    }
}

#[test]
fn small_program_snapshot() {
    let dump = mir("#[entry] fn main()->i32 { var i32 x = 0; while x < 10 { x++; } return x; }");
    let expected = "\
// MIR for `main` (phase: built)
fn main() -> i32 {
    let i32 _0;
    let i32 _1;
    let bool _2;
    debug x => _1;

    bb0: {
        StorageLive(_1);
        _1 = const 0_i32;
        goto -> bb1;
    }

    bb1: {
        _2 = Lt(copy _1, const 10_i32);
        switchInt(copy _2) -> [0: bb3, otherwise: bb2];
    }

    bb2: {
        _1 = Add(copy _1, const 1_i32);
        goto -> bb1;
    }

    bb3: {
        _0 = copy _1;
        StorageDead(_1);
        return;
    }
}
";
    assert_eq!(dump, expected);
}

// ── Expressions ───────────────────────────────────────────────────────────────

#[test]
fn and_or_lower_to_branches_and_xor_to_bit_xor() {
    // The right side has a block of its own; the other edge gives the
    // result the left side decides.
    let dump = mir("fn f(bool a, bool b)->bool { return a and b; }");
    assert_in_order(
        &dump,
        &[
            "switchInt(copy _1) -> [0: bb2, otherwise: bb1];",
            "bb1: {",
            "_0 = copy _2;",
            "bb2: {",
            "_0 = const false;",
        ],
    );
    let dump = mir("fn f(bool a, bool b)->bool { return a or b; }");
    assert_in_order(
        &dump,
        &[
            "switchInt(copy _1) -> [0: bb2, otherwise: bb1];",
            "bb1: {",
            "_0 = const true;",
            "bb2: {",
            "_0 = copy _2;",
        ],
    );
    let dump = mir("fn f(bool a, bool b)->bool { return a xor b; }");
    assert!(dump.contains("_0 = BitXor(copy _1, copy _2)"), "{dump}");
    assert!(!dump.contains("switchInt"), "{dump}");
}

/// A condition made of `and`, `or` and `not` branches straight to the
/// blocks it chooses between, with no `bool` built in between.
#[test]
fn logical_conditions_branch_without_a_temporary() {
    let body = "{ return 1; } return 2; }";
    for (condition, switches) in [
        ("a and b", 2),
        ("a or b", 2),
        ("not (a and b)", 2),
        ("a and (b or c)", 3),
        ("not (a or not b) and c", 3),
    ] {
        let dump = mir(&format!(
            "fn f(bool a, bool b, bool c)->i32 {{ if {condition} {body}"
        ));
        assert_eq!(
            dump.matches("switchInt(").count(),
            switches,
            "{condition}\n{dump}"
        );
        assert!(!dump.contains("const false"), "{condition}\n{dump}");
        assert!(!dump.contains("const true"), "{condition}\n{dump}");
    }
}

#[test]
fn calls_write_their_destination_and_continue() {
    let dump = mir("fn g(i32 x)->i32 { return x; } fn f()->i32 { return g(1) + 2; }");
    assert_in_order(
        &dump,
        &[
            "_1 = g(const 1_i32) -> bb1;",
            "bb1: {",
            "_0 = Add(copy _1, const 2_i32);",
        ],
    );
}

#[test]
fn conditional_expression_writes_both_branches() {
    let dump = mir("fn f(bool c)->i32 { return 1 if c else 2; }");
    assert_in_order(
        &dump,
        &[
            "switchInt(copy _1) -> [0: bb2, otherwise: bb1];",
            "bb1: {",
            "_0 = const 1_i32;",
            "goto -> bb3;",
            "bb2: {",
            "_0 = const 2_i32;",
            "goto -> bb3;",
            "bb3: {",
            "return;",
        ],
    );
}

#[test]
fn comparison_widening_is_an_explicit_cast() {
    let dump = mir("fn f(i32 a, i64 b)->bool { return a < b; }");
    assert_in_order(
        &dump,
        &["= copy _1 as i64 (IntToInt);", "_0 = Lt(copy _3, copy _2);"],
    );
}

#[test]
fn references_and_pointers_lower_to_deref_projections() {
    let dump = mir("fn f(&mut i32 r, *i32 p)->i32 { r = *p; return r; }");
    assert!(dump.contains("(*_1) = copy (*_2);"), "{dump}");
    assert!(dump.contains("_0 = copy (*_1);"), "{dump}");
}

#[test]
fn address_of_keeps_its_flavor() {
    let dump = mir("fn f()->i32 { let i32 x = 1; let *i32 p = @x; let &i32 r = @x; return x; }");
    assert!(dump.contains("_2 = @raw _1;"), "{dump}");
    assert!(dump.contains("_3 = @ref _1;"), "{dump}");
}

// ── Evaluation order ──────────────────────────────────────────────────────────

#[test]
fn place_operand_is_read_before_a_later_call() {
    // `h` may write through `p`: the left operand must be read first.
    let dump = mir("fn h(*i32 p)->i32 { return *p + h(p); }");
    assert_in_order(
        &dump,
        &[
            "_2 = copy (*_1);",
            "_3 = h(copy _1) -> bb1;",
            "_0 = Add(copy _2, copy _3);",
        ],
    );
}

#[test]
fn place_operand_without_later_effects_is_not_copied() {
    let dump = mir("fn f(*i32 p, i32 a)->i32 { return *p + a; }");
    assert!(dump.contains("_0 = Add(copy (*_1), copy _2);"), "{dump}");
}

#[test]
fn assignment_target_pointer_is_fixed_before_the_value() {
    let dump = mir("fn h(*mut i32 p)->i32 { *p = h(p); return 0; }");
    assert_in_order(
        &dump,
        &[
            "_2 = copy _1;",
            "_3 = h(copy _1) -> bb1;",
            "(*_2) = copy _3;",
        ],
    );
}

#[test]
fn compound_assignment_reads_the_old_value_after_the_operand() {
    let dump = mir("fn h(*mut i32 p)->i32 { *p += h(p); return 0; }");
    assert_in_order(
        &dump,
        &[
            "_2 = copy _1;",
            "_3 = h(copy _1) -> bb1;",
            "(*_2) = Add(copy (*_2), copy _3);",
        ],
    );
}

#[test]
fn call_arguments_are_evaluated_left_to_right() {
    let dump =
        mir("fn g(i32 a, i32 b)->i32 { return a; } fn f(i32 x)->i32 { return g(x, g(x, 1)); }");
    assert_in_order(
        &dump,
        &[
            "_2 = copy _1;",
            "_3 = g(copy _1, const 1_i32) -> bb1;",
            "_0 = g(copy _2, copy _3) -> bb2;",
        ],
    );
}

// ── Control flow ──────────────────────────────────────────────────────────────

#[test]
fn if_without_else_joins_without_an_extra_block() {
    let dump = mir("fn f(i32 n)->i32 { var i32 a = n; if a > 0 { a = 0; } return a; }");
    assert_in_order(
        &dump,
        &[
            "switchInt(copy _3) -> [0: bb2, otherwise: bb1];",
            "bb1: {",
            "goto -> bb3;",
            "bb2: {",
            "goto -> bb3;",
            "bb3: {",
            "_0 = copy _2;",
        ],
    );
}

#[test]
fn if_with_diverging_branches_diverges() {
    let dump = mir("fn f(bool c)->i32 { if c { return 1; } else { return 2; } }");
    assert!(!dump.contains("end_of_body"), "{dump}");
    assert_eq!(dump.matches("return;").count(), 2, "{dump}");
}

#[test]
fn statements_after_return_are_not_lowered() {
    let dump = mir("fn f(i32 n)->i32 { var i32 a = n; return 1; a = 2; return a; }");
    assert_eq!(dump.matches("return;").count(), 1, "{dump}");
    assert!(!dump.contains("const 2_i32"), "{dump}");
}

#[test]
fn falling_off_the_end_is_end_of_body() {
    let dump = mir("fn f(i32 n)->i32 { var i32 a = n; a = 1; }");
    assert!(dump.contains("end_of_body;"), "{dump}");
}

#[test]
fn infinite_loop_without_break_diverges() {
    let dump = mir("fn f()->i32 { loop { } }");
    assert!(!dump.contains("end_of_body"), "{dump}");
    assert!(dump.contains("goto -> bb1;"), "{dump}");
}

#[test]
fn labeled_jumps_leave_the_scopes_of_the_inner_loops() {
    let dump = mir(
        "fn f(i32 n)->i32 { var i32 a = n; outer: while a > 0 { let i32 t = a; \
         loop { let i32 u = t; if u == 3 { continue outer; } if u == 5 { break outer; } a--; break; } } \
         return a; }",
    );
    // `u` dies on both labeled jumps and on the inner `break`; `t` dies on
    // both labeled jumps and on the back edge of the outer loop.
    assert_eq!(dump.matches("StorageDead(_5);").count(), 3, "{dump}");
    assert_eq!(dump.matches("StorageDead(_4);").count(), 3, "{dump}");
}

#[test]
fn until_loop_swaps_the_switch_targets() {
    let dump = mir("fn f(i32 n)->i32 { var i32 a = n; until a == 0 { a--; } return a; }");
    assert!(
        dump.contains("switchInt(copy _3) -> [0: bb2, otherwise: bb3];"),
        "{dump}"
    );
}

#[test]
fn do_while_tests_the_condition_after_the_body() {
    let dump = mir("fn f(i32 n)->i32 { var i32 a = n; do { a--; } while a > 0 return a; }");
    assert_in_order(
        &dump,
        &[
            "bb1: {",
            "_2 = Sub(copy _2, const 1_i32);",
            "goto -> bb2;",
            "bb2: {",
            "Gt(copy _2, const 0_i32);",
            "-> [0: bb3, otherwise: bb1];",
        ],
    );
}

#[test]
fn do_loop_whose_body_always_breaks_has_no_latch() {
    let dump = mir("fn f(i32 a)->i32 { do { break; } while a > 0 return a; }");
    assert!(!dump.contains("Gt("), "{dump}");
}

#[test]
fn break_and_continue_end_storage_of_inner_scopes() {
    let dump = mir(
        "fn f(i32 n)->i32 { var i32 a = n; while a > 0 { let i32 t = a; if t == 3 { continue; } \
         if t == 5 { break; } a--; } return a; }",
    );
    // `t` dies on the `continue` edge, the `break` edge, and the back edge.
    assert_eq!(dump.matches("StorageDead(_4);").count(), 3, "{dump}");
}

#[test]
fn return_ends_storage_of_every_scope() {
    let dump = mir("fn f()->i32 { let i32 x = 1; if true { let i32 y = 2; return y; } return x; }");
    assert_in_order(
        &dump,
        &[
            "_0 = copy _2;",
            "StorageDead(_2);",
            "StorageDead(_1);",
            "return;",
        ],
    );
}

#[test]
fn named_return_value_is_an_uninitialized_local() {
    let dump = mir("fn f()->i32 r { r = 3; r += 2; return r; }");
    assert!(!dump.contains("const 0_i32"), "{dump}");
    assert_in_order(
        &dump,
        &[
            "debug r => _1;",
            "StorageLive(_1);",
            "_1 = const 3_i32;",
            "_1 = Add(copy _1, const 2_i32);",
            "_0 = copy _1;",
            "StorageDead(_1);",
            "return;",
        ],
    );
}

#[test]
fn built_bodies_contain_only_built_terminators() {
    let program = build("fn f(i32 n)->i32 { var i32 a = n; while a > 0 { a--; } }");
    let body = program.body(DefId::new(0)).expect("`f` has a body");
    let has_end = body
        .basic_blocks()
        .iter()
        .any(|block| matches!(block.terminator.kind, TerminatorKind::EndOfBody));
    assert!(has_end);
}

#[test]
fn externs_are_declarations_without_bodies_and_have_unknown_effects() {
    let program = build(
        "extern fn external(i32 value) -> i32;
         fn caller() -> i32 { return external(7); }",
    );
    let external = DefId::new(0);
    assert!(program.body(external).is_none());
    let metadata = program.metadata(external).expect("extern metadata");
    assert!(metadata.is_extern);
    assert!(metadata.unchecked);
    assert_eq!(
        metadata.effects,
        xenonc::middle::effects::EffectSet::Unknown
    );
    assert!(program.body(DefId::new(1)).is_some());
}

// ── Tuples ────────────────────────────────────────────────────────────────────

#[test]
fn tuples_are_built_by_aggregates_and_written_by_element() {
    let dump = mir("fn f(i32 a)->i32 { var (i32, bool) t = (a, true); t.0 += 1; return t.0; }");
    assert_in_order(
        &dump,
        &[
            "debug t => _2;",
            "_2 = (copy _1, const true);",
            "_2.0 = Add(copy _2.0, const 1_i32);",
            "_0 = copy _2.0;",
        ],
    );
}

#[test]
fn multiple_named_results_are_returned_as_a_tuple() {
    let dump = mir("fn f()->i32 q, bool r { q = 1; r = true; return; }");
    assert_in_order(
        &dump,
        &[
            "fn f() -> (i32, bool) {",
            "debug q => _1;",
            "debug r => _2;",
            "_1 = const 1_i32;",
            "_2 = const true;",
            "_0 = (copy _1, copy _2);",
            "return;",
        ],
    );
}

#[test]
fn unit_function_falls_off_the_end_with_unit() {
    let dump = mir("fn f() { let i32 x = 1; }");
    assert_in_order(
        &dump,
        &[
            "fn f() -> () {",
            "StorageDead(_1);",
            "_0 = const ();",
            "return;",
        ],
    );
    assert!(!dump.contains("end_of_body"), "{dump}");
}

#[test]
fn tuple_equality_evaluates_both_sides_before_comparing() {
    let dump = mir("fn g(i32 x)->(i32, i32) { return x, x; }\n\
         fn f()->bool { return g(1) == g(2); }");
    let f = &dump[dump.find("fn f()").expect("f is dumped")..];
    // Each call runs exactly once, both before any element comparison.
    assert_eq!(f.matches("= g(").count(), 2, "{f}");
    assert_in_order(
        f,
        &[
            "_1 = g(const 1_i32)",
            "_2 = g(const 2_i32)",
            "_3 = Eq(copy _1.0, copy _2.0);",
            "_4 = Eq(copy _1.1, copy _2.1);",
            "_5 = BitAnd(copy _3, copy _4);",
            "_0 = copy _5;",
        ],
    );
}

#[test]
fn tuple_inequality_negates_the_element_comparison() {
    let dump = mir("fn f((i32, bool) a, (i32, bool) b)->bool { return a != b; }");
    assert_in_order(
        &dump,
        &[
            "_3 = Eq(copy _1.0, copy _2.0);",
            "_4 = Eq(copy _1.1, copy _2.1);",
            "_5 = BitAnd(copy _3, copy _4);",
            "_0 = Not(copy _5);",
        ],
    );
}

#[test]
fn tuple_equality_snapshots_a_place_before_side_effects() {
    // `g` may change `t` through the pointer, so `t` is read first.
    let dump = mir("fn g(*(i32, i32) p)->(i32, i32) { return 1, 2; }\n\
         fn f()->bool { let (i32, i32) t = (1, 2); return t == g(@t); }");
    let f = &dump[dump.find("fn f()").expect("f is dumped")..];
    assert_in_order(f, &["_2 = copy _1;", "= g(", "Eq(copy _2.0,"]);
}

// ── Structs ───────────────────────────────────────────────────────────────────

#[test]
fn struct_arguments_evaluate_in_source_order() {
    let dump = mir("struct P { i32 a; i32 b; }\n\
         fn first() -> i32 { return 1; }\n\
         fn second() -> i32 { return 2; }\n\
         fn f() -> P { return P(b = first(), a = second()); }");
    // `b` is written first, so its value is computed first; the struct
    // still stores `a` first.
    assert_in_order(&dump, &["fn f()", "= first()", "= second()", "= P(copy _"]);
    let aggregate = dump
        .lines()
        .find(|line| line.contains("= P(copy"))
        .expect("an aggregate assignment");
    let (first_call, second_call) = (
        call_destination(&dump, "first()"),
        call_destination(&dump, "second()"),
    );
    assert!(
        aggregate.contains(&format!("P(copy {second_call}, copy {first_call})")),
        "{dump}"
    );
}

/// The local that receives the result of the call written `call`.
fn call_destination(dump: &str, call: &str) -> String {
    let line = dump
        .lines()
        .find(|line| line.contains(&format!("= {call}")))
        .unwrap_or_else(|| panic!("no call `{call}` in:\n{dump}"));
    line.trim()
        .split(' ')
        .next()
        .expect("a destination")
        .to_owned()
}

#[test]
fn struct_fields_lower_to_field_projections() {
    let dump = mir("struct P { i32 a; i32 b; }\n\
         fn f(P q) -> i32 { var P p = q; p.b = 3; return p.b; }\n\
         fn g(P x, P y) -> bool { return x == y; }");
    assert!(dump.contains("_2.1 = const 3_i32"), "{dump}");
    // Equality compares field by field.
    assert_in_order(
        &dump,
        &[
            "fn g(",
            "Eq(copy _1.0, copy _2.0)",
            "Eq(copy _1.1, copy _2.1)",
            "BitAnd(",
        ],
    );
}

// ── `repeat` and `for` ────────────────────────────────────────────────────────

#[test]
fn repeat_continue_reaches_increment() {
    let dump = mir("fn f(u8 n) { repeat n { continue; } }");
    // The header tests the counter; the body's `continue` goes to the latch,
    // which adds one and returns to the header.
    assert_in_order(
        &dump,
        &[
            "bb1: {",
            "Lt(",
            "switchInt(",
            "bb2: {",
            "goto -> bb4;",
            "bb4: {",
            "AddWrapping(",
            "const 1_u8",
            "goto -> bb1;",
        ],
    );
}

#[test]
fn for_range_matches_while() {
    let dump = mir("fn f(u8 n) -> u8 { var u8 s = 0; for i in 0 until n { s += i; } return s; }");
    // One header testing `counter < end`, as the hand-written `while` has,
    // and nothing that can trap.
    assert_eq!(dump.matches("switchInt(").count(), 1, "{dump}");
    assert_eq!(dump.matches("Lt(").count(), 1, "{dump}");
    assert!(!dump.contains("assert"), "{dump}");
    assert_in_order(
        &dump,
        &["Lt(", "switchInt(", "Add(", "const 1_u8", "goto -> bb1;"],
    );
}

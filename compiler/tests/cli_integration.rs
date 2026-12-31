//! CLI smoke tests (`check` exit codes, etc.).

use assert_cmd::Command;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `xenonc`, with the standard library of this checkout whatever the
/// environment names: `--std-dir` in a test's own arguments still wins.
fn xenonc() -> Command {
    let mut command = Command::cargo_bin("xenonc").expect("cargo_bin xenonc");
    command.env(
        "XENON_STD_DIR",
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../library"),
    );
    command
}

#[test]
fn check_succeeds_on_tests_main_xe() {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("../tests/main.xe");
    xenonc()
        .args(["check", p.to_str().expect("utf8 path")])
        .assert()
        .success();
}

#[cfg(feature = "llvm-backend")]
#[test]
fn user_struct_write_does_not_shadow_the_std_internal_write() {
    let source = concat!(
        "// stdout: 41\n",
        "from std import print;\n",
        "struct write {}\n",
        "#[entry] fn main() { print(41); }\n",
    );
    for args in [&[][..], &["-Z", "borrowck=whole"][..]] {
        assert_eq!(compile_and_run_with(source, args), 0);
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn a_struct_named_print_needs_no_import() {
    let source = concat!(
        "struct print { i32 value; }\n",
        "#[entry] fn main() -> u8 {\n",
        "    let print item = print(value = 7);\n",
        "    return u8.checked(item.value);\n",
        "}\n",
    );
    for args in [&[][..], &["-Z", "borrowck=whole"][..]] {
        assert_eq!(compile_and_run_with(source, args), 7);
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn a_local_print_and_write_need_no_std() {
    let source = "fn print(i128 value) {}\nextern fn write(i32 fd);\n\
                  #[entry] fn main() { print(1); }\n";
    assert_eq!(compile_and_run_with(source, &[]), 0);
}

/// `-Z borrowck=whole` switches the borrow check back to whole-value
/// loans: a program only per-field loans accept is rejected again.
#[test]
fn borrowck_whole_mode_flag() {
    let mut probe = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    probe.push("tests/borrowck_probes/field_view_replace.xe");
    let probe = probe.to_str().expect("utf8 path");
    let check = |flags: &[&str]| {
        let mut command = xenonc();
        command.arg("check").args(flags).arg(probe);
        command.assert()
    };
    check(&[]).success();
    check(&["-Z", "borrowck=places"]).success();
    check(&["-Z", "borrowck=whole"])
        .failure()
        .stderr(predicates::str::contains(
            "cannot write `x` while it is borrowed",
        ));
    check(&["-Z", "borrowck=everything"])
        .failure()
        .stderr(predicates::str::contains(
            "unknown borrow check mode `everything`: expected `places` or `whole`",
        ));
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_arrays_with_copy_equality_and_nested_places() {
    let source = "
        struct Cell { [2]u8 values; }
        impl Cell { fn bump(&mut self) { self.values[1] += 1; } }
        fn make()->[2]u8 { return [3, 4]; }
        fn get([2]u8 a, u1 i)->u8 { return a[i]; }
        #[entry] fn main()->u8 {
            var [2][2]u8 a = [make(), [5, 6]];
            let [2][2]u8 copy = a;
            a[0][1]++;
            if copy != [[3, 4], [5, 6]] { return 1; }
            if a == copy { return 2; }
            var Cell c = Cell(values = a[0]);
            c.bump();
            let &mut [2]u8 row = @a[1];
            row[0] = 7;
            let [0]u8 empty = [];
            if empty != [] { return 3; }
            var [2]u0 zeros = [0, 0];
            zeros[1] = 0;
            if zeros != [0, 0] { return 4; }
            let [2]&mut u8 refs = [@row[0], @c.values[0]];
            refs[0] = 9;
            refs[1] = 1;
            let *mut [2][2]u8 pointer = @a;
            (*pointer)[1][1] = 8;
            if c.values != [1, 6] { return 5; }
            return get(c.values, 1) + a[1][0] + a[1][1];
        }";
    for args in [vec![], vec!["-O", "3"]] {
        assert_eq!(run_status_with(source, &args).code(), Some(23));
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn array_comparison_loops_preserve_values_and_evaluation_order() {
    let source = "
        struct Cell { [2]u8 values; bool flag; }
        fn id(&[2]u8 a)->&[2]u8 { return a; }
        fn left(&[2]u8 a, &mut u32 log)->[2]u8 { log = log * 10 + 1; return a; }
        fn right(&mut [2]u8 a, &mut u32 log)->[2]u8 { log = log * 10 + 2; a[0] = 3; return a; }
        #[entry] fn main()->u8 {
            var [2]u8 a = [1, 2];
            var u32 log = 0;
            if left(@a, @log) == right(@a, @log) { return 1; }
            if log != 12 { return 2; }
            a = [1, 2];
            if a == right(@a, @log) { return 3; }
            if log != 122 { return 4; }
            if id(@a)[0] != 3 { return 5; }
            var [2]u8 zero = [0, 0];
            if zero != [0, 0] { return 6; }
            var Cell cell = Cell(values = zero, flag = false);
            if cell != Cell(values = [0, 0], flag = false) { return 7; }
            let u8 x = 0;
            if [x, 0] != [0, 0] { return 8; }
            return 9;
        }";
    for args in [vec![], vec!["-O", "3"]] {
        assert_eq!(run_status_with(source, &args).code(), Some(9));
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn arrays_snapshot_assignment_targets_and_broadcast_values_once() {
    let source = "
        fn base(*mut [5]u8 a, &mut u32 log)->*mut [5]u8 { log = log * 10 + 1; return a; }
        fn index(&mut u32 log, i32 i)->i32 { log = log * 10 + 2; return i; }
        fn value(&mut u32 log)->u8 { log = log * 10 + 3; return 7; }
        fn change(&mut i32 i)->u8 { i = 1; return 9; }
        #[entry] fn main()->u8 {
            var [5]u8 a = [0 repeat 5];
            var u32 log = 0;
            (*base(@a, @log))[index(@log, 0), index(@log, 2), index(@log, 4)] = value(@log);
            if log != 12223 { return 1; }
            if a != [7, 0, 7, 0, 7] { return 2; }
            var i32 i = 0;
            a[i] = change(@i);
            if a[0] != 9 or a[1] != 0 { return 3; }
            a[0, 0] = value(@log);
            if log != 122233 { return 4; }
            var [2][2]u8 grid = [[0, 0], [0, 0]];
            grid[0, 1] = [1, 2];
            grid[0][0] = 3;
            if grid != [[3, 2], [1, 2]] { return 5; }
            return a[0] + a[2] + a[4];
        }";
    assert_eq!(compile_and_run(source), 21);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn arrays_trap_on_runtime_bounds_failures() {
    for (ty, value) in [("i8", "-1"), ("u8", "2"), ("u128", "18446744073709551616")] {
        for operation in [
            "return a[i];",
            "a[i] = 3; return 0;",
            "a[0, i] = 3; return 0;",
        ] {
            let source = format!(
                "fn access({ty} i)->u8 {{ var [2]u8 a = [1, 2]; {operation} }}
                 #[entry] fn main()->u8 {{ return access({value}); }}"
            );
            let status = run_status(&source);
            let trapped = if cfg!(windows) {
                // Windows reports LLVM's trap as STATUS_ILLEGAL_INSTRUCTION.
                status.code() == Some(0xC000_001D_u32 as i32)
            } else {
                status.code().is_none()
            };
            assert!(trapped, "{ty}: {operation} should trap: {status:?}");
        }
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn strings_run() {
    let source = r#"from std import print;
        // stdout: héllo, wörld 😀
        // stdout: héllo,
        // stdout: wörld 😀
        // stdout: 1
        // stdout: 1
        // stdout: RIFF
        // stdout: 0IFF
        // stdout: 3
        // stdout: tab	"quoted" {braces} \
        fn first_word(str s) -> str {
            for u8 b in s.bytes() with i {
                if b == 32 { return @s[0 until i]; }
            }
            return s;
        }
        // A literal is static data: it outlives the function.
        fn greeting() -> str { return "héllo, wörld 😀"; }
        fn show([4]u8 tag) -> str {
            return "RIFF" if tag[0] == 82 else "0IFF";
        }
        #[entry]
        fn main() {
            let str text = greeting();
            print(text);
            print(first_word(text));
            print(@text[first_word(text).length + 1 to last]);
            print(1 if first_word(text) == "héllo," and text != "héllo" else 0);
            // Each `[4]u8` gets its own copy of the bytes.
            var [4]u8 tag = "RIFF";
            tag[0] = 48;
            let [4]u8 again = "RIFF";
            let []u8 seen = @again;
            print(1 if seen == "RIFF" else 0);
            print(show(again));
            print(show(tag));
            print((tag.length - 1) as i128);
            print("tab\t\"quoted\" \{braces} \\");
        }"#;
    assert_eq!(compile_and_run(source), 0);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn str_cuts_trap_inside_a_character() {
    // `é` is two bytes: 1 and 2 cut it, 0, 3 and the end do not.
    for (start, end, trap) in [
        ("0", "1", false),
        ("1", "3", false),
        ("0", "2", true),
        ("2", "6", true),
        ("3", "6", false),
    ] {
        let source = format!(
            "fn cut(str s, usize i, usize j) -> u8 {{ let str t = @s[i until j]; return u8.checked(t.length); }}
             #[entry] fn main() -> u8 {{ return cut(\"h\u{e9}llo\", {start}, {end}); }}"
        );
        let status = run_status(&source);
        assert_eq!(trapped(&status), trap, "{start} until {end}: {status:?}");
    }
}

/// The Windows console's UTF-16 encoder from std, run on any host.
#[cfg(feature = "llvm-backend")]
#[test]
fn std_utf16_encoder_never_splits_a_character() {
    let main = r#"
        // stdout: 2 2 97 98
        // stdout: 2 1 233
        // stdout: 4 2 55357 56832
        // stdout: 1 1 97
        // stdout: 0 0
        // stdout: 1 1 97
        // stdout: 0 0
        // stdout: 0 0
        // stdout: 0 0
        // stdout: 0 0
        // stdout: 6 4 104 55357 56832 33
        fn show([]u8 text, usize room) {
            var [4]u16 units = [0 repeat 4];
            let (usize, usize) step = encode_utf16(text, @units[0 until room]);
            print(step.0 as i128);
            print(step.1 as i128);
            let []u16 encoded = @units[0 until step.1];
            for u16 unit in encoded { print(unit as i128); }
        }
        #[entry]
        fn main() {
            show("ab", 4);
            show("é", 4);
            show("\u{1F600}", 4);
            show("a\u{1F600}", 2);
            show("\u{1F600}", 1);
            show("a\xFFb", 4);
            show("\xE2\x82", 4);
            show("\xC0\x80", 4);
            show("\xED\xA0\x80", 4);
            show("\xF4\x90\x80\x80", 4);
            show("h\u{1F600}!", 4);
        }
    "#;
    let source = format!(
        "from std import print;\n{}\n{main}",
        include_str!("../../library/std/io/utf16.xe")
    );
    let output = run_output_with(&source, &[]);
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    // One number per line: compare them as the lines above group them.
    let numbers = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let expected = expected_stdout(main).expect("the test has stdout lines");
    assert_eq!(numbers(&stdout), numbers(&expected), "{stdout}");
}

/// std's Windows `write_buffer`, run on any host with stand-ins for
/// kernel32: a missing standard handle fails, a file gets the bytes, a
/// console gets the valid UTF-8 and fails at the rest.
#[cfg(feature = "llvm-backend")]
#[test]
fn std_windows_write_buffer_with_stand_ins() {
    let windows = include_str!("../../library/std/io/platform_windows.xe")
        .replace("from std.io.utf16 import encode_utf16;", "");
    // The externs, by their first words, and the stand-ins for them. The
    // handle tells the stand-ins what to be: 0x1 a file, 0x2 a console.
    let stand_ins = [
        (
            "extern fn GetStdHandle(",
            "fn GetStdHandle(u32 which) -> *u8 { return handle(which); }",
        ),
        (
            "extern fn GetConsoleMode(",
            "fn GetConsoleMode(*u8 console, *mut u32 mode) -> i32 { \
             return 1 if console as usize == 2 else 0; }",
        ),
        (
            "extern fn WriteFile(",
            "fn WriteFile(*u8 file, *u8 buffer, u32 count, *mut u32 written, *u8 overlapped) \
             -> i32 { *written = count; return 1; }",
        ),
        (
            "extern fn WriteConsoleW(",
            "fn WriteConsoleW(*u8 console, *u16 buffer, u32 count, *mut u32 written, \
             *u8 reserved) -> i32 { *written = 1 if count > 1 else count; return 1; }",
        ),
    ];
    let mut windows: Vec<String> = windows.lines().map(str::to_owned).collect();
    for (start, stand_in) in stand_ins {
        let line = windows
            .iter_mut()
            .find(|line| line.starts_with(start))
            .unwrap_or_else(|| panic!("no `{start}` in the Windows file"));
        *line = stand_in.to_owned();
    }
    let main = r#"
        // The handle `which` asks for: -11 is standard output.
        fn handle(u32 which) -> *u8 {
            if which == 4294967285 { return @0x0; }
            if which == 4294967284 { return @0xFFFFFFFFFFFFFFFF; }
            if which == 1 { return @0x1; }
            return @0x2;
        }
        #[entry]
        fn main() {
            print(write_buffer(1, "abc") as i128);
            print(write_buffer(2, "abc") as i128);
        }
    "#;
    // Standard output and error both fail: null, then every bit set.
    let source = format!(
        "from std import print;\n{}\n{}\n{main}",
        include_str!("../../library/std/io/utf16.xe"),
        windows.join("\n")
    );
    let output = run_output_with(&source, &[]);
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    assert_eq!(
        stdout.split_whitespace().collect::<Vec<_>>(),
        ["-1", "-1"],
        "{stdout}"
    );
    // A file, then a console: written a unit at a time, then refused at
    // the byte that is not UTF-8.
    let source = source
        .replace("return @0x0; }", "return @0x1; }")
        .replace("return @0xFFFFFFFFFFFFFFFF; }", "return @0x2; }")
        .replace(
            "print(write_buffer(2, \"abc\") as i128);",
            "print(write_buffer(2, \"h\u{e9}llo\") as i128); \
             print(write_buffer(2, \"a\\xFFb\") as i128);",
        );
    let output = run_output_with(&source, &[]);
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    assert_eq!(
        stdout.split_whitespace().collect::<Vec<_>>(),
        ["3", "6", "-1"],
        "{stdout}"
    );
    // A console chunk ends before a character, never inside one: with a
    // cap of 4 bytes, "abc\u{e9}" is written 3 bytes, then 2, rather than
    // failing at the cut `\u{e9}`. Bytes that cannot start a character are
    // not UTF-8, and refused. A file takes any bytes, 4 at a time.
    let source = source
        .replace("2147483647", "4")
        .replace(
            "print(write_buffer(1, \"abc\") as i128);",
            "print(write_buffer(1, \"\\x80\\x80\\x80\\x80\\x80\\x80\") as i128);",
        )
        .replace(
            "print(write_buffer(2, \"h\u{e9}llo\") as i128);",
            "print(write_buffer(2, \"abc\u{e9}\") as i128); \
             print(write_buffer(2, \"\u{e9}\") as i128); \
             print(write_buffer(2, \"\\x80\\x80\\x80\\x80\\x80\\x80\") as i128);",
        );
    let output = run_output_with(&source, &[]);
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    assert_eq!(
        stdout.split_whitespace().collect::<Vec<_>>(),
        ["4", "3", "2", "-1", "-1"],
        "{stdout}"
    );
}

/// Whether a program ended by LLVM's trap.
#[cfg(feature = "llvm-backend")]
fn trapped(status: &std::process::ExitStatus) -> bool {
    if cfg!(windows) {
        // Windows reports LLVM's trap as STATUS_ILLEGAL_INSTRUCTION.
        status.code() == Some(0xC000_001D_u32 as i32)
    } else {
        status.code().is_none()
    }
}

/// `s until e` down starts at `e + 1`, which must not wrap to 0 for the
/// largest `e`: the bounds check fails with or without overflow checks.
#[cfg(feature = "llvm-backend")]
#[test]
fn walks_down_until_the_largest_index_trap_when_arithmetic_wraps() {
    for (sequence, ty, stop) in [
        ("s[last until stop]", "usize", "18446744073709551615"),
        ("s[2 until stop by -1]", "usize", "18446744073709551615"),
        ("a[2 until stop by -1]", "u32", "4294967295"),
    ] {
        let source = format!(
            "fn f([]i32 s, [3]i32 a, {ty} stop) -> u8 {{ \
             var u8 n = 0; for i32 x in {sequence} {{ n += 1; }} return n; }}\n\
             #[entry] fn main() -> u8 {{ let [3]i32 a = [1, 2, 3]; return f(@a, a, {stop}); }}"
        );
        for opt in ["0", "1", "3"] {
            let status = run_status_with(&source, &["-O", opt]);
            assert!(trapped(&status), "-O{opt}: {sequence}: {status:?}");
        }
    }
}

/// An index list of a slice stores into the slice as it was before the
/// value was evaluated, as a single index does, even if the value assigns
/// the slice anew: here to a shorter one, whose bounds do not matter.
#[cfg(feature = "llvm-backend")]
#[test]
fn an_index_list_keeps_the_slice_it_was_taken_of() {
    let source = "from std import print;
        // stdout: 8
        // stdout: 8
        // stdout: 3
        // stdout: 5
        fn replace(*mut []mut i32 slot, []mut i32 other) -> i32 { *slot = other; return 8; }
        fn store(*mut []mut i32 slot, []mut i32 other) { (*slot)[0, last] = replace(slot, other); }
        #[entry] fn main() {
            var [2]i32 a = [1, 2];
            var [1]i32 b = [3];
            var []mut i32 s = @a;
            store(@s, @b);
            print(a[0] as i128);
            print(a[1] as i128);
            print(b[0] as i128);
            // The value may still read the slice.
            var [3]i32 c = [1, 5, 2];
            let []mut i32 t = @c;
            t[0, last] = t[1];
            print(t[last] as i128);
        }";
    assert_eq!(compile_and_run(source), 0);
}

/// A bound inside `[]` is never negative, even the `-1` that a loop over
/// numbers counts down to: it traps, in a loop, a copy or a comparison.
#[cfg(feature = "llvm-backend")]
#[test]
fn walks_down_until_a_negative_bound_trap() {
    let run = |body: &str, k: i32, opt: &str| {
        let source = format!(
            "fn f([]mut i32 s, [3]i32 a, i64 i, i64 k) -> u8 {{ var u8 n = 0; {body} return n; }}\n\
             #[entry] fn main() -> u8 {{ \
             var [3]i32 a = [1, 2, 3]; let [3]i32 b = a; return f(@a, b, 2, {k}); }}"
        );
        run_status_with(&source, &["-O", opt])
    };
    for opt in ["0", "3"] {
        for base in ["s", "a"] {
            for range in ["last until k", "i until k by -1"] {
                let body = format!("for i32 x in {base}[{range}] {{ n += 1; }}");
                for k in [-1, -2] {
                    let status = run(&body, k, opt);
                    assert!(trapped(&status), "-O{opt}: {body} k={k}: {status:?}");
                }
                // From 0 to the length, as before.
                assert_eq!(run(&body, 0, opt).code(), Some(2), "-O{opt}: {body}");
                assert_eq!(run(&body, 2, opt).code(), Some(0), "-O{opt}: {body}");
            }
            assert_eq!(
                run(
                    &format!("for i32 x in {base}[last until k] {{ n += 1; }}"),
                    3,
                    opt
                )
                .code(),
                Some(0)
            );
            for body in [
                format!("var [3]i32 c = a; c[0 to last] = {base}[last until k];"),
                format!("if {base}[last until k] == a {{ n = 1; }}"),
            ] {
                let status = run(&body, -1, opt);
                assert!(trapped(&status), "-O{opt}: {body}: {status:?}");
            }
        }
        // Until 0 of no elements is still empty.
        let none = "let []i32 e = @s[0 until 0]; for i32 x in e[last until k] { n += 1; }";
        assert_eq!(run(none, 0, opt).code(), Some(0), "-O{opt}");
        assert!(trapped(&run(none, -1, opt)), "-O{opt}");
        // A loop over numbers has no elements to stay within.
        let numbers = "for i64 x in i until k by -1 { n += 1; }";
        assert_eq!(run(numbers, -1, opt).code(), Some(3), "-O{opt}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn slices_trap_on_runtime_bounds_failures() {
    // `n` is 4 at runtime, out of sight of the compiler.
    for operation in [
        "return s[n];",
        "s[n] = 1; return 0;",
        "let []u8 t = @s[0 until n + 1]; return 0;",
        "let []u8 t = @s[1 to n]; return 0;",
        "let []u8 t = @s[n - 1 until n - 2]; return 0;",
        "let []u8 t = @s[n + 1 to last]; return 0;",
        "let []u8 t = @s[i64.checked(n) - 5 to 2]; return 0;",
        "let []u8 e = @s[0 until 0]; return e[last];",
        "let []u8 e = @s[n until n]; return e[0];",
    ] {
        let source = format!(
            "fn access([]mut u8 s, usize n) -> u8 {{ {operation} }}
             #[entry] fn main() -> u8 {{ var [4]u8 a = [1, 2, 3, 4]; return access(@a, a.length); }}"
        );
        let status = run_status(&source);
        assert!(trapped(&status), "{operation} should trap: {status:?}");
    }
    // At the edges, nothing traps: an empty range at the end, `to last` of
    // an empty slice.
    let source = "fn edges([]u8 s, usize n) -> u8 {
             let []u8 end = @s[n until n];
             let []u8 none = @end[0 to last];
             let []u8 all = @s[0 to n - 1];
             return all[last] + u8.checked(none.length) + u8.checked(end.length);
         }
         #[entry] fn main() -> u8 { let [4]u8 a = [1, 2, 3, 4]; return edges(@a, 4); }";
    assert_eq!(compile_and_run(source), 4);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn slices_run() {
    let source = "from std import print;
        // stdout: 10
        // stdout: 5
        // stdout: 9
        // stdout: 12
        // stdout: 1
        // stdout: 0
        // stdout: 1
        fn sum([]i32 s) -> i32 { var i32 t = 0; for i32 x in s { t += x; } return t; }
        fn double([]mut i32 s) { for &mut i32 x in s { x *= 2; } }
        fn first(&mut [4]i32 a) -> []mut i32 { return @a[0 until 2]; }
        #[entry] fn main() {
            var [4]i32 a = [1, 2, 3, 4];
            print(sum(@a) as i128);
            print(sum(@a[1 to 2]) as i128);
            double(@a[2 to last]);
            let []i32 tail = @a[3 to last];
            print(sum(@a[2 until 3]) as i128 + tail[last] as i128 - 5);
            let []i32 whole = @a;
            print((tail.pointer as usize - whole.pointer as usize) as i128);
            let []mut i32 head = first(@a);
            head[last] = 0;
            let [2]i32 copy = [1, 0];
            print(1 if head == @copy and head != @copy[0 until 1] else 0);
            print(a[1] as i128);
            let []i32 none = @a[0 until 0];
            print(1 if none == @a[4 until 4] else 0);
        }";
    assert_eq!(compile_and_run(source), 0);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn range_places_run() {
    let source = "from std import print;
        // stdout: 654321
        // stdout: 135321
        // stdout: 345656
        // stdout: 345345
        // stdout: 534
        // stdout: 45045
        // stdout: palindrome
        // stdout: not a palindrome
        // stdout: empty
        fn show([]i32 s) {
            var i128 line = 0;
            for i32 x in s { line = line * 10 + x as i128; }
            print(line);
        }
        fn shift([]mut i32 s, usize k) { s[0 until s.length - k] = s[k until s.length]; }
        fn unshift([]mut i32 s, usize k) { s[k to last] = s[0 until s.length - k]; }
        fn palindrome([]i32 s) -> bool { return s == s[last to 0]; }
        #[entry] fn main() {
            var [6]i32 a = [1, 2, 3, 4, 5, 6];
            var [6]i32 b = [0 repeat 6];
            b[0 to last] = a[last to 0];
            show(@b);
            b[0 until 3] = a[0 until 6 by 2];
            show(@b);
            shift(@a, 2);
            show(@a);
            unshift(@a, 3);
            show(@a);
            var [3]i32 d = [0, 0, 0];
            for i32 x in a[last to 1 by -2] { d[0 to last] = [d[1], d[2], x]; }
            show(@d);
            for &mut i32 x in a[0 to last by 3] { x = 0; }
            show(@a);
            let [5]i32 p = [1, 2, 3, 2, 1];
            if palindrome(@p) and p[0 until 2] == p[last to 3] { print(\"palindrome\"); }
            if not palindrome(@a) { print(\"not a palindrome\"); }
            let []i32 e = @a[0 until 0];
            var [0]i32 none = [];
            none[0 until 0] = e[last to 0];
            for i32 x in e[last to 0] { print(x as i128); }
            if palindrome(e) { print(\"empty\"); }
        }";
    assert_eq!(compile_and_run(source), 0);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn copies_between_ranges_whose_overlap_is_unknown_move_memory() {
    // Through two pointers to one array, and through a range of a range,
    // where the ranges lie is not compared: `memmove` finds the direction.
    let source = "from std import print;
        // stdout: 10012345
        // stdout: 10123455
        // stdout: 10101255
        // stdout: 10101012
        fn show([7]i32 a) {
            var i128 line = 1;
            for i32 x in a { line = line * 10 + x as i128; }
            print(line);
        }
        #[entry] fn main() {
            var [7]i32 a = [0, 1, 2, 3, 4, 5, 6];
            let *mut [7]i32 p = @a;
            let *mut [7]i32 q = @a;
            (*p)[1 until 7] = (*q)[0 until 6];
            show(a);
            (*q)[0 until 6] = (*p)[1 until 7];
            show(a);
            a[2 until 5][0 until 3] = a[0 until 3];
            show(a);
            a[last to 4] = a[0 until 5][last to 2];
            show(a);
        }";
    assert_eq!(compile_and_run(source), 0);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn range_places_of_different_lengths_compare_unequal() {
    // As for slices, a comparison checks the lengths first: different
    // lengths are unequal, never a trap. `n` is 4 at runtime.
    let source = "fn compare([]u8 s, usize n) -> u8 {
             var u8 seen = 0;
             if s[0 until n - 1] == s[last to 0] { seen += 1; }
             if s[0 until n - 1] != s[last to 0] { seen += 2; }
             if s[0 until n by 2] == s[0 until 1] { seen += 4; }
             if s[0 until n by 2] != s[1 to 1] { seen += 8; }
             if s[0 until 0] == s[last to n] { seen += 16; }
             return seen;
         }
         #[entry] fn main() -> u8 { let [4]u8 b = [1, 2, 2, 1]; return compare(@b, b.length); }";
    assert_eq!(compile_and_run(source), 2 + 8 + 16);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn range_places_trap_on_runtime_failures() {
    // `n` is 4 at runtime, out of sight of the compiler. A range that runs
    // down is checked as the mirror of one that runs up.
    for operation in [
        // Lengths differ.
        "s[0 until n - 1] = t[last to 0];",
        "s[0 until 2] = t[0 until n by 4];",
        "if s[0 until 1] == t[n until n] { } let u8 z = s[n];",
        // `last to i` mirrors `i to last`: `i` at most the length.
        "for u8 x in t[last to n + 1] { }",
        // `j to i by -1` mirrors `i to j`: `j` below the length.
        "for u8 x in t[n to 0 by -1] { }",
        "for u8 x in t[n - 1 to n + 1 by -1] { }",
        // `last - 1` of nothing is no index.
        "let []u8 e = @t[0 until 0]; for u8 x in e[last - 1 to 0] { }",
    ] {
        let source = format!(
            "fn access([]mut u8 s, []u8 t, usize n) {{ {operation} }}
             #[entry] fn main() -> u8 {{
                 var [4]u8 a = [1, 2, 3, 4]; let [4]u8 b = a;
                 access(@a, @b, b.length); return 0;
             }}"
        );
        let status = run_status(&source);
        assert!(trapped(&status), "{operation} should trap: {status:?}");
    }
    // At the edges, nothing traps: down from `last` of nothing to 0, down
    // to the length, `j until i` down to one past the start.
    let source = "fn edges([]u8 t, usize n) -> u8 {
             let []u8 e = @t[0 until 0];
             var u8 seen = 0;
             for u8 x in e[last to 0] { seen += 1; }
             for u8 x in t[last to n] { seen += 1; }
             for u8 x in t[n - 1 until n - 1 by -1] { seen += 1; }
             for u8 x in t[n - 1 to n by -1] { seen += 1; }
             for u8 x in t[n - 1 until 0 by -1] { seen += x; }
             return seen;
         }
         #[entry] fn main() -> u8 { let [4]u8 b = [1, 2, 3, 4]; return edges(@b, b.length); }";
    assert_eq!(compile_and_run(source), 9);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn empty_ranges_are_valid_within_the_elements_or_at_their_end() {
    // Lengths 0 and 3 at runtime. A bare `last` bound computes no `last`:
    // on no elements the range is empty. `j until j` is empty in both
    // directions, `j` at the length included.
    let source = "from std import print;
        // stdout: 0
        // stdout: 1
        // stdout: 0
        // stdout: 0
        // stdout: 0
        // stdout: 321
        // stdout: 0
        // stdout: 0
        // stdout: 0
        // stdout: 0
        // stdout: 0
        // stdout: 0
        fn count([]i32 s) -> i128 { var i128 n = 0; for &i32 x in s { n += 1; } return n; }
        fn down(&[]i32 s, usize j) -> i128 {
            var i128 n = 0; for &i32 x in s[j until j by -1] { n += 1; } return n;
        }
        fn back(&[]i32 s) -> i128 {
            var i128 t = 0; for &i32 x in s[last to 0] { t = t * 10 + x as i128; } return t;
        }
        #[entry] fn main() {
            var [3]i32 a = [1, 2, 3];
            let []i32 none = @a[0 until 0];
            let []i32 all = @a;
            print(count(@none[last to last]));
            print(count(@all[last to last]));
            print(count(@none[0 to last]));
            print(count(@none[last until last]));
            for &i32 x in none[last to 0] { print(9); }
            for &i32 x in none[last to last] { print(9); }
            for &i32 x in none[last until 0] { print(9); }
            for &i32 x in all[last until 3] { print(9); }
            print(back(@none));
            print(back(@all));
            print(down(@all, 3));
            print(down(@none, 0));
            print(count(@all[3 until 3]));
            print(count(@none[0 until 0]));
            // On arrays, with constant bounds.
            var i128 n = 0;
            for &i32 x in a[3 until 3 by -1] { n += 1; }
            print(n);
            let [0]i32 z = [];
            for &i32 x in z[last to last] { n += 1; }
            for &i32 x in z[last to 0] { n += 1; }
            print(n);
        }";
    assert_eq!(compile_and_run(source), 0);
    // Past the end, or with elements at the end: traps. `last` alone and
    // arithmetic on it still need elements.
    for operation in [
        "for u8 x in t[n until n - 1 by -1] { }",
        "for u8 x in t[n + 1 until n + 1 by -1] { }",
        "for u8 x in t[n + 1 until n + 1] { }",
        "let []u8 e = @t[0 until 0]; let u8 x = e[last];",
        "let []u8 e = @t[0 until 0]; for u8 x in e[last - 1 to last] { }",
        // A bare `last` bound never traps by itself; the other bound is
        // still checked, as in `5 to last`.
        "let []u8 e = @t[0 until 0]; for u8 x in e[last to 5] { }",
        "let []u8 e = @t[0 until 0]; for u8 x in e[5 to last] { }",
        "let []u8 three = @t[0 until 3]; for u8 x in three[last to 5] { }",
        "let []u8 three = @t[0 until 3]; for u8 x in three[last until 4] { }",
    ] {
        let source = format!(
            "fn access([]u8 t, usize n) {{ {operation} }}
             #[entry] fn main() -> u8 {{
                 let [4]u8 b = [1, 2, 3, 4];
                 access(@b, b.length); return 0;
             }}"
        );
        let status = run_status(&source);
        assert!(trapped(&status), "{operation} should trap: {status:?}");
    }
}

/// The base of an index, a range or the left side of `==` is the one from
/// before the index, the bounds or the right side run: here they re-point
/// `p` to `b`, and `a` is still read.
#[cfg(feature = "llvm-backend")]
#[test]
fn bases_are_kept_before_operands_that_change_them() {
    let source = "from std import print;
        // stdout: 1
        // stdout: 1
        // stdout: 1
        fn retarget(&mut &[2]i32 p, &[2]i32 other) -> usize { p = other; return 0; }
        fn swap(&mut &[2]i32 p, &[2]i32 other) -> [1]i32 { p = other; return [1]; }
        #[entry] fn main() {
            let [2]i32 a = [1, 1];
            let [2]i32 b = [7, 7];
            var &[2]i32 p = @a;
            print(p[retarget(@p, @b)] as i128);
            p = @a;
            let []i32 s = @p[retarget(@p, @b) until 2];
            print(s[0] as i128);
            p = @a;
            if p[0 until 1] == swap(@p, @b) { print(1); } else { print(0); }
        }";
    assert_eq!(compile_and_run(source), 0);
}

/// Bounds are evaluated in the order written, also when the range runs
/// down; a huge step visits the first element once; `last to last` down
/// visits the last element, or none of none; `last` in a conditional
/// bound makes the range run down.
#[cfg(feature = "llvm-backend")]
#[test]
fn walks_evaluate_and_count_as_written() {
    let source = "from std import print;
        // stdout: 12
        // stdout: 12
        // stdout: 5
        // stdout: 145
        // stdout: 0
        // stdout: 7
        // stdout: 0
        // stdout: 4321
        // stdout: 4321
        fn hi(&mut i32 t) -> usize { t = t * 10 + 1; return 2; }
        fn lo(&mut i32 t) -> usize { t = t * 10 + 2; return 0; }
        fn sum([]i32 s) -> i32 {
            var i32 t = 0;
            for &i32 x in s[0 to last by 18446744073709551615] { t += x; }
            for &i32 x in s[last to 0 by -2] { t += x * 10; }
            return t;
        }
        fn tail([]i32 s) -> i32 {
            var i32 t = 0;
            for &i32 x in s[last to last by -1] { t += x; }
            return t;
        }
        fn back(bool flag) -> i32 {
            let [4]i32 a = [1, 2, 3, 4];
            var i32 t = 0;
            for &i32 x in a[(last if flag else 0) to 0] { t = t * 10 + x; }
            return t;
        }
        fn id(usize x) -> usize { return x; }
        // `last` in a call's argument is still this range's: it runs down.
        fn called() -> i32 {
            let [4]i32 a = [1, 2, 3, 4];
            var i32 t = 0;
            for &i32 x in a[id(last) to 0] { t = t * 10 + x; }
            return t;
        }
        #[entry] fn main() {
            var [4]i32 a = [5, 6, 7, 8];
            var i32 trace = 0;
            for &i32 x in a[hi(@trace) to lo(@trace) by -1] { }
            print(trace as i128);
            trace = 0;
            for &i32 x in a[hi(@trace) until lo(@trace) by -1] { }
            print(trace as i128);
            var i32 once = 0;
            for &i32 x in a[0 to last by 18446744073709551615] { once += x; }
            print(once as i128);
            print(sum(@a) as i128);
            print(sum(@a[0 until 0]) as i128);
            print(tail(@a[0 until 3]) as i128);
            print(tail(@a[0 until 0]) as i128);
            print(back(true) as i128);
            print(called() as i128);
        }";
    assert_eq!(compile_and_run(source), 0);
}

/// `.length` of an array still evaluates what it is the length of: a call
/// runs, an index is checked. `last` in an index list of a slice is its
/// last index, and traps on no elements.
#[cfg(feature = "llvm-backend")]
#[test]
fn lengths_and_index_lists_evaluate_their_bases() {
    let source = "from std import print;
        // stdout: 1
        // stdout: 3
        // stdout: 9
        fn make(&mut i32 c) -> [3]i32 { c += 1; return [1, 2, 3]; }
        fn inner([2][3]i32 a, usize i) -> usize { return a[i].length; }
        fn mark([]mut u8 s) { s[0, last] = 9; }
        #[entry] fn main() {
            var i32 c = 0;
            let usize n = make(@c).length;
            print(c as i128);
            let [2][3]i32 a = [[1, 2, 3], [4, 5, 6]];
            print(inner(a, 1) as i128);
            var [3]u8 b = [1, 2, 3];
            mark(@b);
            print(b[2] as i128);
        }";
    assert_eq!(compile_and_run(source), 0);
    for operation in [
        "let [2][3]i32 a = [[1, 2, 3], [4, 5, 6]]; let usize k = a[n].length;",
        "var [0]u8 e = []; let []mut u8 s = @e; s[0, last] = 9;",
    ] {
        let source = format!(
            "fn access(usize n) {{ {operation} }}
             #[entry] fn main() -> u8 {{ access(5); return 0; }}"
        );
        let status = run_status(&source);
        assert!(trapped(&status), "{operation} should trap: {status:?}");
    }
}

/// Literals beside a range place have their own length: compared, a
/// different length is unequal; copied, a runtime length is checked when
/// the program runs.
#[cfg(feature = "llvm-backend")]
#[test]
fn literals_beside_range_places_keep_their_length() {
    let source = "from std import print;
        // stdout: 0
        // stdout: 1
        // stdout: 2
        fn put([]mut i32 s) { s[0 to last] = [1, 2]; }
        #[entry] fn main() {
            var [3]i32 a = [1, 2, 3];
            print(1 if a[0 until 2] == [1] else 0);
            print(1 if [1, 2] == a[0 until 2] else 0);
            put(@a[1 to last]);
            print(a[2] as i128);
        }";
    assert_eq!(compile_and_run(source), 0);
    let status = run_status(
        "fn put([]mut i32 s) { s[0 to last] = [1, 2]; }
         #[entry] fn main() -> u8 { var [3]i32 a = [1, 2, 3]; put(@a); return 0; }",
    );
    assert!(
        trapped(&status),
        "a copy of 2 into 3 should trap: {status:?}"
    );
}

/// Borrow-check cases that used to panic the compiler: a constant index
/// past `u32` inside a range, and a range of `&mut` slots indexed again.
#[test]
fn ranges_of_ranges_do_not_crash_the_borrow_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, source, expected) in [
        (
            "huge.xe",
            "fn f([]i32 s) -> i32 { return s[2 until 4][4294967294]; }\n#[entry] fn main() {}\n",
            Some("array index out of bounds"),
        ),
        (
            "slots.xe",
            "fn f([2]&mut i32 refs) { refs[0 until 2][0] = 1; }\n#[entry] fn main() {}\n",
            None,
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, source).expect("write source");
        let assert = xenonc()
            .args(["check", path.to_str().expect("utf8 path")])
            .assert()
            .stderr(predicates::prelude::PredicateBooleanExt::not(
                predicates::str::contains("panicked"),
            ));
        match expected {
            Some(message) => {
                assert.failure().stderr(predicates::str::contains(message));
            }
            None => {
                assert.success();
            }
        }
    }
}

#[test]
fn arrays_require_initialization_and_report_bounds_in_json() {
    for target in ["a[0]", "a[0, 1]"] {
        let diagnostic = single_json_diagnostic(
            "check",
            &format!(
                "#[entry] fn main() {{ }} fn f()->[2]u8 a {{ {target} = 1; a = [1, 2]; return; }}"
            ),
        );
        assert_eq!(diagnostic["code"], "mir-analysis", "{diagnostic}");
    }
    let diagnostic = single_json_diagnostic(
        "check",
        "#[entry] fn main() { var [2]u8 a = [1, 2]; let i32 i = 1 + 1; a[i] = 0; }",
    );
    assert_eq!(diagnostic["code"], "known-panic", "{diagnostic}");
    assert!(
        diagnostic["message"]
            .as_str()
            .expect("message")
            .contains("array index out of bounds")
    );
}

#[test]
fn check_emits_runtime_mir_without_codegen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("mir.xe");
    std::fs::write(
        &path,
        "#[entry]\nfn main() -> u8 { let u8 value = 40 + 2; return value; }\n",
    )
    .expect("write");

    let output = xenonc()
        .args(["check", path.to_str().expect("utf8 path"), "--emit", "mir"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let mir = String::from_utf8(output).expect("MIR output is UTF-8");
    assert!(mir.contains("phase: runtime"), "{mir}");
    assert!(mir.contains("fn main() -> u8"), "{mir}");
}

#[test]
fn compile_emits_mir_without_native_codegen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("mir.xe");
    let out_dir = dir.path().join("build");
    std::fs::create_dir_all(&out_dir).expect("create out dir");
    std::fs::write(&source, "#[entry]\nfn main() -> u8 { return 7; }\n").expect("write");

    xenonc()
        .args([
            "compile",
            source.to_str().expect("utf8 path"),
            "--emit",
            "mir",
            "--out-dir",
            out_dir.to_str().expect("utf8 path"),
        ])
        .assert()
        .success();

    let mir = std::fs::read_to_string(out_dir.join("out.mir")).expect("read MIR output");
    assert!(mir.contains("phase: runtime"), "{mir}");
    assert!(!out_dir.join("out.o").exists());
}

#[cfg(not(feature = "llvm-backend"))]
#[test]
fn native_codegen_requires_the_llvm_feature() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("program.xe");
    std::fs::write(&source, "#[entry]\nfn main() {}\n").expect("write");

    let output = xenonc()
        .args(["compile", source.to_str().expect("utf8 path")])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(output).expect("stderr is UTF-8");
    assert!(stderr.contains("llvm-backend"), "{stderr}");
}

#[test]
fn check_fails_on_semantic_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("bad.xe");
    let mut f = std::fs::File::create(&path).expect("create");
    writeln!(f, "fn f()->u32 {{ while 1 {{ }} return 0; }}").expect("write");
    drop(f);

    xenonc()
        .args(["check", path.to_str().expect("utf8 path")])
        .assert()
        .failure();
}

/// Runs `command` on `source`, expecting it to fail with exactly one JSON
/// diagnostic, and returns that diagnostic.
fn single_json_diagnostic(command: &str, source: &str) -> serde_json::Value {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("bad.xe");
    std::fs::write(&path, source).expect("write");
    let output = xenonc()
        .args([
            command,
            path.to_str().expect("utf8 path"),
            "--emit",
            "mir",
            "--error-format",
            "json",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr);
    serde_json::from_str(stderr.trim()).unwrap_or_else(|_| panic!("JSON: {stderr}"))
}

#[test]
fn semantic_errors_precede_entry_point_errors() {
    for source in [
        "fn f()->i32 { return missing; }",
        "#[entry] fn f()->u32 { return missing; }",
        "#[entry] fn f(i32 value)->i32 { return missing; }",
    ] {
        for command in ["check", "compile"] {
            let diagnostic = single_json_diagnostic(command, source);
            assert_eq!(diagnostic["code"], "semantic", "{source}");
            assert_eq!(
                diagnostic["message"], "undefined variable `missing`",
                "{source}"
            );
        }
    }
}

/// Attributes are checked while collecting items, before any body.
#[test]
fn attribute_errors_precede_body_errors() {
    for (source, message) in [
        (
            "#[unknown] fn f()->i32 { return missing; }",
            "unknown attribute `unknown`",
        ),
        (
            "#[entry] fn f()->i32 { return missing; } #[entry] fn g()->i32 { return 0; }",
            "multiple `#[entry]` functions",
        ),
    ] {
        for command in ["check", "compile"] {
            let diagnostic = single_json_diagnostic(command, source);
            assert_eq!(diagnostic["code"], "semantic", "{source}");
            let found = diagnostic["message"].as_str().expect("message");
            assert!(found.starts_with(message), "{source}: {found}");
        }
    }
}

#[test]
fn known_panics_are_compile_errors() {
    for (source, message) in [
        (
            "#[entry] fn main() -> u8 { return 1 / 0; }",
            "attempt to divide by zero",
        ),
        (
            "#[entry] fn main() { let u8 x = 200 + 100; }",
            "the result of this operation doesn't fit in `u8`: use `+%` if it should wrap around",
        ),
        (
            "#[entry] fn main() { let i8 x = -100; let i8 y = x - 100; }",
            "the result of this operation doesn't fit in `i8`: use `-%` if it should wrap around",
        ),
        (
            "#[entry] fn main() { let i64 x = 1 << 62; let i64 y = x * 2; }",
            "the result of this operation doesn't fit in `i64`: use `*%` if it should wrap around",
        ),
        (
            "#[entry] fn main() { let [2]i8 a = [-(-128) repeat 2]; }",
            "the result of this operation doesn't fit in `i8`: use `0 -% x` if it should wrap around",
        ),
        (
            "#[entry] fn main() { let [2](i8, i32) a = [(-(-128), 1) repeat 2]; }",
            "the result of this operation doesn't fit in `i8`: use `0 -% x` if it should wrap around",
        ),
        (
            "#[entry] fn main() -> u8 { let u8 z = 0; return 7 % z; }",
            "attempt to calculate the remainder with a divisor of zero",
        ),
        (
            "#[entry] fn main() -> u8 { let i32 n = 300; return u8.checked(n); }",
            "attempt to cast a value the target type cannot represent exactly",
        ),
        (
            "#[entry] fn main() { let f64 x = 2.5; let i32 n = x as i32; }",
            "attempt to cast a value the target type cannot represent exactly",
        ),
        (
            "#[entry] fn main() { let i64 big = 16777217; let f32 x = big as f32; }",
            "attempt to cast a value the target type cannot represent exactly",
        ),
        (
            "#[entry] fn main() { let f16 x = 2.5; let i32 n = x as i32; }",
            "attempt to cast a value the target type cannot represent exactly",
        ),
        (
            "#[entry] fn main() { let f64 x = 0.1; let f16 y = x as f16; }",
            "attempt to cast a value the target type cannot represent exactly",
        ),
    ] {
        for command in ["check", "compile"] {
            let diagnostic = single_json_diagnostic(command, source);
            assert_eq!(diagnostic["code"], "known-panic", "{source}");
            let found = diagnostic["message"].as_str().expect("message");
            assert!(found.ends_with(message), "{source}: {found}");
        }
    }
}

#[test]
fn entry_point_is_still_validated_after_successful_typecheck() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("no_entry.xe");
    std::fs::write(&path, "fn f()->i32 { return 0; }").expect("write");
    xenonc()
        .args([
            "check",
            path.to_str().expect("utf8 path"),
            "--error-format",
            "json",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no `#[entry]` function found"));
}

#[test]
fn check_json_error_format_is_valid_json_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("bad.xe");
    std::fs::write(&path, "fn f()->u32 { while 1 { } return 0; }\n").expect("write");

    let out = xenonc()
        .args([
            "check",
            path.to_str().expect("utf8 path"),
            "--error-format",
            "json",
        ])
        .assert()
        .failure();

    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    let line = stderr.lines().next().expect("one json line");
    let v: serde_json::Value = serde_json::from_str(line).expect("stderr is json");
    assert_eq!(v["type"], "error");
}

/// End-to-end compile of a program exercising pointers, references, double
/// indirection, and reference parameters.
#[test]
#[cfg(feature = "llvm-backend")]
fn compile_succeeds_on_pointers_and_references() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ptr.xe");
    let out_dir = dir.path().join("build");
    std::fs::create_dir_all(&out_dir).expect("create out dir");
    std::fs::write(
        &path,
        concat!(
            "fn increment(&mut i32 value) -> i32 {\n",
            "    value = value + 1;\n",
            "    return value;\n",
            "}\n",
            "#[entry]\n",
            "fn main() {\n",
            "    var i32 x = 42;\n",
            "    let *mut i32 p = @x;\n",
            "    *p = 10;\n",
            "    let &mut i32 r = @x;\n",
            "    r = r + 5;\n",
            "    let **mut i32 pp = @p;\n",
            "    **pp = **pp + 1;\n",
            "    increment(@x);\n",
            "}\n",
        ),
    )
    .expect("write");

    xenonc()
        .args([
            "compile",
            path.to_str().expect("utf8 path"),
            "--out-dir",
            out_dir.to_str().expect("utf8 path"),
        ])
        .assert()
        .success();
}

/// Address literals wider than the target pointer must be rejected at codegen.
#[test]
fn compile_fails_on_oversized_address_literal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("big.xe");
    let out_dir = dir.path().join("build");
    std::fs::create_dir_all(&out_dir).expect("create out dir");
    std::fs::write(
        &path,
        "#[entry]\nfn main() { let *u32 dev = @0xFFFFFFFFFFFFFFFFFF; }\n",
    )
    .expect("write");

    xenonc()
        .args([
            "compile",
            path.to_str().expect("utf8 path"),
            "--out-dir",
            out_dir.to_str().expect("utf8 path"),
        ])
        .assert()
        .failure();
}

/// Compiles `src` and runs the resulting binary, returning its exit code:
/// the same without optimizations and at `-O 3`.
#[cfg(feature = "llvm-backend")]
fn compile_and_run(src: &str) -> i32 {
    let code = compile_and_run_with(src, &["-O", "0"]);
    let optimized = compile_and_run_with(src, &["-O", "3"]);
    assert_eq!(code, optimized, "`-O 3` changes the exit code of\n{src}");
    code
}

#[cfg(feature = "llvm-backend")]
fn compile_and_run_with(src: &str, args: &[&str]) -> i32 {
    let output = run_output_with(src, args);
    // Byte for byte, on Windows too: std writes the bytes it is given.
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    if let Some(expected) = expected_stdout(src) {
        assert_eq!(
            stdout, expected,
            "stdout did not match the source directives"
        );
    }
    output.status.code().expect("process exited with a code")
}

#[cfg(feature = "llvm-backend")]
fn expected_stdout(src: &str) -> Option<String> {
    let lines: Vec<_> = src
        .lines()
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix("// stdout:")
                .map(|line| line.strip_prefix(' ').unwrap_or(line))
        })
        .collect();
    (!lines.is_empty()).then(|| format!("{}\n", lines.join("\n")))
}

#[cfg(feature = "llvm-backend")]
#[test]
fn stdout_expectations_preserve_leading_whitespace() {
    assert_eq!(
        expected_stdout("// stdout:  leading space\n// stdout:\ttab\n"),
        Some(" leading space\n\ttab\n".to_owned())
    );
}

/// std's `write` extern, on hosts where std declares one: Windows std
/// writes with kernel32 instead.
#[cfg(all(feature = "llvm-backend", not(windows)))]
fn std_write_declaration() -> &'static str {
    "extern fn write(i32 fd, *u8 buffer, usize count) -> isize;\n"
}

/// Compiles `src` and runs the resulting binary, returning how it ended:
/// the same way without optimizations and at `-O 3`.
#[cfg(feature = "llvm-backend")]
fn run_status(src: &str) -> std::process::ExitStatus {
    let status = run_status_with(src, &["-O", "0"]);
    let optimized = run_status_with(src, &["-O", "3"]);
    assert_eq!(status, optimized, "`-O 3` changes how this ends:\n{src}");
    status
}

/// Compiles `src` with the extra `compile` arguments `args` and runs the
/// resulting binary, returning how it ended.
#[cfg(feature = "llvm-backend")]
fn run_status_with(src: &str, args: &[&str]) -> std::process::ExitStatus {
    run_output_with(src, args).status
}

/// Compiles `src` with the extra `compile` arguments `args` and captures its
/// output.
#[cfg(feature = "llvm-backend")]
fn run_output_with(src: &str, args: &[&str]) -> std::process::Output {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("prog.xe");
    let out_dir = dir.path().join("build");
    std::fs::create_dir_all(&out_dir).expect("create out dir");
    std::fs::write(&path, src).expect("write");

    xenonc()
        .args([
            "compile",
            path.to_str().expect("utf8 path"),
            "--out-dir",
            out_dir.to_str().expect("utf8 path"),
        ])
        .args(args)
        .assert()
        .success();

    std::process::Command::new(out_dir.join("out"))
        .output()
        .expect("run compiled binary")
}

#[cfg(feature = "llvm-backend")]
#[test]
fn print_writes_signed_and_unsigned_integer_boundaries() {
    let source = concat!(
        "// stdout: 0\n",
        "// stdout: 1\n",
        "// stdout: -1\n",
        "// stdout: 9\n",
        "// stdout: 10\n",
        "// stdout: 9223372036854775807\n",
        "// stdout: -9223372036854775808\n",
        "// stdout: 18446744073709551615\n",
        "// stdout: 170141183460469231731687303715884105727\n",
        "// stdout: -170141183460469231731687303715884105728\n",
        "from std import print;\n",
        "#[entry] fn main() {\n",
        "    print(0); print(1); print(-1); print(9); print(10);\n",
        "    let i64 signed_max = 9223372036854775807;\n",
        "    let i64 signed_min = -9223372036854775808;\n",
        "    let u64 unsigned_max = 18446744073709551615;\n",
        "    print(signed_max as i128); print(signed_min as i128);\n",
        "    print(unsigned_max as i128);\n",
        "    print(170141183460469231731687303715884105727);\n",
        "    print(-170141183460469231731687303715884105728);\n",
        "}\n",
    );
    for args in [&[][..], &["-Z", "borrowck=whole"][..]] {
        assert_eq!(compile_and_run_with(source, args), 0);
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn internal_symbols_coexist_with_libc_and_std_print() {
    let source = concat!(
        "// stdout: 23\n",
        "from std import print;\n",
        "fn write(i32 value) -> i32 { return value + 1; }\n",
        "fn exit(i32 value) -> i32 { return value + 2; }\n",
        "fn malloc(i32 value) -> i32 { return value + 3; }\n",
        "#[entry] fn main() -> u8 {\n",
        "    if write(1) != 2 or exit(1) != 3 or malloc(1) != 4 { return 1; }\n",
        "    print(23);\n",
        "    return 0;\n",
        "}\n",
    );
    for args in [&[][..], &["-Z", "borrowck=whole"][..]] {
        assert_eq!(compile_and_run_with(source, args), 0);
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn a_local_print_is_not_std_print() {
    let source = concat!(
        "fn print(i128 value) {}\n",
        "#[entry] fn main() { print(1); }\n",
    );
    let output = run_output_with(source, &[]);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
}

#[cfg(feature = "llvm-backend")]
fn nm_has_symbol(symbols: &str, expected_type: &str, expected_name: &str) -> bool {
    symbols.lines().any(|line| {
        let mut fields = line.split_whitespace().rev();
        let name = fields.next().unwrap_or_default();
        let symbol_type = fields.next().unwrap_or_default();
        symbol_type == expected_type && name.trim_start_matches('_') == expected_name
    })
}

#[cfg(feature = "llvm-backend")]
#[test]
fn nm_symbol_checks_accept_macos_leading_underscores() {
    let symbols = "                 U _write\n0000000000000a64 T _main\n";
    assert!(nm_has_symbol(symbols, "U", "write"));
    assert!(nm_has_symbol(symbols, "T", "main"));
}

#[cfg(all(feature = "llvm-backend", not(windows)))]
#[test]
fn matching_user_write_extern_is_shared_with_print() {
    let source = format!(
        "// stdout: 31\nfrom std import print;\n{}#[entry] fn main() {{ print(31); }}\n",
        std_write_declaration()
    );
    for args in [&[][..], &["-Z", "borrowck=whole"][..]] {
        assert_eq!(compile_and_run_with(&source, args), 0);
    }
}

#[cfg(not(windows))]
#[test]
fn conflicting_user_write_extern_reports_both_signatures() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("conflict.xe");
    std::fs::write(
        &source,
        "from std import print;\nextern fn write(i64 fd, *u8 buffer, usize count) -> isize;\n\
         #[entry] fn main() { print(1); }\n",
    )
    .expect("write source");
    let std_signature = "fn(i32, *u8, usize) -> isize";
    xenonc()
        .args(["check", source.to_str().expect("utf8 path")])
        .assert()
        .failure()
        .stderr(predicates::str::contains("fn(i64, *u8, usize) -> isize"))
        .stderr(predicates::str::contains(std_signature))
        .stderr(predicates::str::contains(format!(
            "{}:2:8",
            source.display()
        )));
}

#[test]
fn a_source_file_must_be_utf8() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("latin1.xe");
    std::fs::write(&source, b"#[entry] fn main() {} // caf\xe9\n").expect("write source");
    xenonc()
        .args(["check", source.to_str().expect("utf8 path")])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "it is not valid UTF-8, and Xenon source files are UTF-8 text",
        ));
}

#[cfg(feature = "llvm-backend")]
#[test]
fn a_byte_order_mark_is_skipped_only_at_the_start_of_a_file() {
    // At the start, it is skipped; inside a literal, it is a character:
    // three bytes.
    let source = "\u{FEFF}from std import print;
        // stdout: 3
        #[entry] fn main() { let str s = \"\u{FEFF}\"; print(s.length as i128); }";
    assert_eq!(compile_and_run(source), 0);
    // Elsewhere outside a literal, it is no token.
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("bom.xe");
    std::fs::write(&source, "#[entry] fn main() {}\n\u{FEFF}\n").expect("write source");
    xenonc()
        .args(["check", source.to_str().expect("utf8 path")])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid token"));
}

#[test]
fn several_files_on_the_command_line_teach_the_entry_file_model() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = dir.path().join("first.xe");
    let second = dir.path().join("second.xe");
    std::fs::write(&first, "#[entry] fn main() {}\n").expect("write first source");
    std::fs::write(&second, "fn later() {}\n").expect("write second source");

    xenonc()
        .args([
            "check",
            first.to_str().expect("utf8 path"),
            second.to_str().expect("utf8 path"),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "pass only the entry file; other files are found through their imports \
             (`import parser` loads `parser.xe`)",
        ));
}

#[test]
fn crate_options_without_packages_are_not_supported_yet() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("main.xe");
    std::fs::write(&source, "#[entry] fn main() {}\n").expect("write source");
    for (args, message) in [
        (
            vec!["--crate-type", "lib"],
            "only `--crate-type bin` is supported yet",
        ),
        (
            vec!["--crate-name", "demo"],
            "`--crate-name` is not supported yet",
        ),
    ] {
        xenonc()
            .arg("check")
            .args(args)
            .arg(&source)
            .assert()
            .failure()
            .stderr(predicates::str::contains(message));
    }
    xenonc()
        .args(["check", "--crate-type", "bin", "--edition", "2026"])
        .arg(&source)
        .assert()
        .success();
}

#[test]
fn incomplete_functions_are_reported_at_end_of_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("incomplete.xe");
    std::fs::write(&source, "#[entry] fn main() {}\nfn incomplete() {\n").expect("write source");

    xenonc()
        .args(["check", source.to_str().expect("utf8 path")])
        .assert()
        .failure()
        .stderr(predicates::str::contains("parse error"))
        .stderr(predicates::str::contains(format!(
            "{}:2:",
            source.display()
        )));
}

#[test]
fn std_internal_write_is_not_visible_to_user_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("private.xe");
    std::fs::write(
        &source,
        "from std import print;\n#[entry] fn main() { print(1); write(); }\n",
    )
    .expect("write source");
    xenonc()
        .args(["check", source.to_str().expect("utf8 path")])
        .assert()
        .failure()
        .stderr(predicates::str::contains("undefined function `write`"));
}

#[cfg(feature = "llvm-backend")]
#[test]
fn dotted_symbols_survive_object_emission_and_linking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("symbols.xe");
    let out_dir = dir.path().join("build");
    std::fs::create_dir(&out_dir).expect("create output directory");
    std::fs::write(
        &source,
        concat!(
            "from std import print;\n",
            "struct Rect { i32 width; }\n",
            "impl Rect {\n",
            "    fn area(&self) -> i32 { return self.width; }\n",
            "    fn square() -> i32 { return 9; }\n",
            "    i32 doubled { return self.width * 2; }\n",
            "}\n",
            "fn helper() -> i32 { return 1; }\n",
            "fn over(i32 x, &mut u8 y) -> i32 { return x; }\n",
            "fn over((bool, u8) t, *Rect r) -> i32 { return 3; }\n",
            "#[entry] fn main() -> u8 {\n",
            "    let Rect rect = Rect(width = 4);\n",
            "    if rect.area() != 4 or Rect.square() != 9 or rect.doubled != 8 { return 1; }\n",
            "    if helper() != 1 { return 2; }\n",
            "    var u8 y = 0;\n",
            "    if over(2, @y) != 2 or over((true, 1), @rect) != 3 { return 3; }\n",
            "    print(1);\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .expect("write source");
    xenonc()
        .args([
            "compile",
            source.to_str().expect("utf8 path"),
            "--emit",
            "obj",
            "--out-dir",
            out_dir.to_str().expect("utf8 path"),
        ])
        .assert()
        .success();

    let object = out_dir.join("out.o");
    let symbols = std::process::Command::new("nm")
        .arg(&object)
        .output()
        .expect("run nm");
    assert!(symbols.status.success());
    let symbols = String::from_utf8(symbols.stdout).expect("nm output is UTF-8");
    for symbol in [
        "xe.app.helper",
        "xe.app.main",
        "xe.app.Rect.area",
        "xe.app.Rect.square",
        "xe.app.Rect.doubled.get",
        "xe.std.io.print(i128)",
        "xe.std.io.print(str)",
        // Overloads carry their parameter types.
        "xe.app.over(i32,&mut_u8)",
        "xe.app.over((bool,u8),*xe.app.Rect)",
    ] {
        assert!(
            symbols.contains(symbol),
            "{symbol} not found in:\n{symbols}"
        );
    }
    // std writes with `write`, or on Windows with kernel32's `WriteFile`.
    let write = if cfg!(windows) { "WriteFile" } else { "write" };
    assert!(
        nm_has_symbol(&symbols, "U", write),
        "unmangled extern symbol `{write}` not found in:\n{symbols}"
    );
    assert!(
        nm_has_symbol(&symbols, "T", "main"),
        "C wrapper symbol `main` not found in:\n{symbols}"
    );

    let executable = out_dir.join("symbols");
    let link = std::process::Command::new("cc")
        .arg(&object)
        .arg("-o")
        .arg(&executable)
        .output()
        .expect("link emitted object");
    assert!(
        link.status.success(),
        "{}",
        String::from_utf8_lossy(&link.stderr)
    );
    let output = std::process::Command::new(executable)
        .output()
        .expect("run linked executable");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn a_struct_cannot_take_the_name_of_the_std_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("root.xe");
    std::fs::write(
        &source,
        "struct std { i32 value; }\n#[entry] fn main() {}\n",
    )
    .expect("write source");
    xenonc()
        .args(["check", source.to_str().expect("utf8 path")])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "`std` is the root of the standard library",
        ));
}

#[cfg(feature = "llvm-backend")]
#[test]
fn c_observes_zero_and_sign_extended_extern_arguments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("abi.xe");
    let out_dir = dir.path().join("build");
    std::fs::create_dir(&out_dir).expect("create output directory");
    std::fs::write(
        &source,
        concat!(
            "extern fn sees_u8(u8 value) -> i32;\n",
            "extern fn sees_i8(i8 value) -> i32;\n",
            "extern fn sees_u32(u32 value) -> i32;\n",
            "extern fn sees_i32(i32 value) -> i32;\n",
            "#[entry] fn main() -> u8 {\n",
            "    if sees_u8(255) != 1 { return 1; }\n",
            "    if sees_i8(-128) != 1 { return 2; }\n",
            "    if sees_u32(4294967295) != 1 { return 3; }\n",
            "    if sees_i32(-2147483648) != 1 { return 4; }\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .expect("write Xenon source");
    let helper = dir.path().join("helper.c");
    std::fs::write(
        &helper,
        concat!(
            "#include <stdint.h>\n",
            "int32_t sees_u8(uint8_t value) { return value == UINT8_MAX; }\n",
            "int32_t sees_i8(int8_t value) { return value == INT8_MIN; }\n",
            "int32_t sees_u32(uint32_t value) { return value == UINT32_MAX; }\n",
            "int32_t sees_i32(int32_t value) { return value == INT32_MIN; }\n",
        ),
    )
    .expect("write C helper");
    xenonc()
        .args([
            "compile",
            source.to_str().expect("utf8 path"),
            "--emit",
            "obj",
            "--out-dir",
            out_dir.to_str().expect("utf8 path"),
        ])
        .assert()
        .success();

    let executable = out_dir.join("abi");
    let link = std::process::Command::new("cc")
        .arg(out_dir.join("out.o"))
        .arg(&helper)
        .arg("-o")
        .arg(&executable)
        .output()
        .expect("link C helper");
    assert!(
        link.status.success(),
        "{}",
        String::from_utf8_lossy(&link.stderr)
    );
    let status = std::process::Command::new(executable)
        .status()
        .expect("run C ABI test");
    assert_eq!(status.code(), Some(0));
}

/// Builds a program whose target and right-hand side each append a digit to a
/// log, so the exit code spells out the order they were evaluated in. `1` is
/// the assignment target, `2` is the right-hand side.
#[cfg(feature = "llvm-backend")]
fn evaluation_order_program(assignment: &str) -> String {
    format!(
        concat!(
            "#[entry]\n",
            "fn main() -> u8 {{\n",
            "    var u8 log = 0;\n",
            "    var u8 cell = 0;\n",
            "    {assignment}\n",
            "    return log;\n",
            "}}\n",
            "fn target(&mut u8 log, *mut u8 cell) -> *mut u8 {{\n",
            "    log = log * 10 + 1;\n",
            "    return cell;\n",
            "}}\n",
            "fn bump(&mut u8 log) -> u8 {{\n",
            "    log = log * 10 + 2;\n",
            "    return 1;\n",
            "}}\n",
        ),
        assignment = assignment
    )
}

/// A compound assignment must evaluate its target before its right-hand side,
/// exactly like the plain assignment below. Lowering the right-hand side first
/// would yield `21`.
#[test]
#[cfg(feature = "llvm-backend")]
fn compound_assignment_evaluates_target_before_value() {
    let code = compile_and_run(&evaluation_order_program(
        "*target(@log, @cell) += bump(@log);",
    ));
    assert_eq!(code, 12, "expected target-then-value evaluation order");
}

#[test]
#[cfg(feature = "llvm-backend")]
fn plain_assignment_evaluates_target_before_value() {
    let code = compile_and_run(&evaluation_order_program(
        "*target(@log, @cell) = bump(@log);",
    ));
    assert_eq!(code, 12, "expected target-then-value evaluation order");
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_wide_integer_shift_float_and_branch_operations() {
    let code = compile_and_run(concat!(
        "// stdout: 5\n",
        "from std import print;\n",
        "#[entry] fn main() {\n",
        "    let i128 wide = 18446744073709551616;\n",
        "    var u8 shifted = 1;\n",
        "    shifted = shifted << 2;\n",
        "    let f64 fraction = 1.5;\n",
        "    if fraction > 1.0 and wide > 0 { print((shifted + 1) as i128); }\n",
        "}\n",
    ));
    assert_eq!(code, 0);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_custom_entry_with_user_main_collision() {
    let code = compile_and_run(concat!(
        "#[entry]\n",
        "fn start() -> u8 { return 9; }\n",
        "fn main() -> i32 { return 0; }\n",
    ));
    assert_eq!(code, 9);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_compares_pointer_values() {
    let code = compile_and_run(concat!(
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    let i32 value = 1;\n",
        "    let *i32 pointer = @value;\n",
        "    if pointer == @value { return 3; }\n",
        "    return 0;\n",
        "}\n",
    ));
    assert_eq!(code, 3);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_conditional_forms() {
    // Each form adds a distinct digit when it takes the expected path.
    let code = compile_and_run(concat!(
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    let bool yes = true;\n",
        "    let bool no = false;\n",
        "    var u8 total = 0;\n",
        "    if no { total += 100; } else if yes { total += 1; } else { total += 100; }\n",
        "    unless no { total += 2; }\n",
        "    unless yes { total += 100; }\n",
        "    total += 4 if yes;\n",
        "    total += 100 if no;\n",
        "    total += 8 unless no;\n",
        "    total += 100 unless yes;\n",
        "    total += 16 if no else 32;\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 47);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_zero_sized_integers() {
    // Each check adds a distinct bit when it holds.
    let code = compile_and_run(concat!(
        "fn id(u0 x) -> u0 { return x; }\n",
        "fn mix(i0 x) -> i0 { return -x + x * x - ~x; }\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    let u0 a = 0;\n",
        "    let i0 b = 0;\n",
        "    var u0 c = id(a);\n",
        "    let i0 d = mix(b);\n",
        "    let *mut u0 p = @c;\n",
        "    *p = a;\n",
        "    let i32 five = 5;\n",
        "    let i8 minus_three = -3;\n",
        "    let i32 x = 3;\n",
        "    var u8 total = 0;\n",
        "    total += 1 if c == a;\n",
        "    total += 2 if d >= b;\n",
        "    total += 4 unless d != b;\n",
        "    total += 8 if a < five;\n",
        "    total += 16 if b > minus_three;\n",
        "    total += 32 if x << a == 3;\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 63);
}

/// A zero-sized divisor always holds `0`, so the division always traps.
#[test]
fn zero_sized_division_is_a_known_panic() {
    let diagnostic = single_json_diagnostic(
        "check",
        "fn div(u0 a, u0 b) -> u0 { return a / b; }\n\
         #[entry]\n\
         fn main() { let u0 z = div(0, 0); }\n",
    );
    assert_eq!(diagnostic["code"], "known-panic");
}

/// No shift amount is below the bit width `0`.
#[test]
fn zero_sized_shifts_are_known_panics() {
    for (ty, op) in [("u0", "<<"), ("u0", ">>"), ("i0", "<<"), ("i0", ">>")] {
        let diagnostic = single_json_diagnostic(
            "check",
            &format!(
                "fn f() -> {ty} {{ return 0 {op} 0; }}\n\
                 #[entry]\n\
                 fn main() {{ var {ty} z = f(); }}\n",
            ),
        );
        assert_eq!(diagnostic["code"], "known-panic", "`0 {op} 0` as `{ty}`");
        assert!(
            diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.ends_with("attempt to shift out of range")),
            "{diagnostic}"
        );
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_complements_literal_zero_sized_integers() {
    for ty in ["u0", "i0"] {
        let code = compile_and_run(&format!(
            "fn f() -> {ty} {{ return ~0; }}\n\
             #[entry]\n\
             fn main() -> u8 {{ var {ty} z = f(); return 7; }}\n",
        ));
        assert_eq!(code, 7, "`~0` as `{ty}`");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_tuples_and_multiple_results() {
    // Each check adds a distinct bit when it holds.
    let code = compile_and_run(concat!(
        "fn divmod(i32 n, i32 d) -> i32 q, i32 r {\n",
        "    q = n / d;\n",
        "    r = n % d;\n",
        "    return;\n",
        "}\n",
        "fn pair() -> i32, bool { return 7, true; }\n",
        "fn nothing() {}\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    var i32 q, i32 r = divmod(17, 5);\n",
        "    q, r = r, q;\n",
        "    var (i32, i32) p = (12, 13);\n",
        "    p.0, p.1 = p.1, p.0;\n",
        "    let i32 a, (bool b, _) = 1, (true, 5);\n",
        "    let _, bool ok = pair();\n",
        "    nothing();\n",
        "    var u8 total = 0;\n",
        "    total += 1 if (q, r) == (2, 3);\n",
        "    total += 2 if p == (13, 12);\n",
        "    total += 4 if ok and b;\n",
        "    total += 8 if (a, ()) != (2, ());\n",
        "    total += 16 if divmod(9, 4).1 == 1;\n",
        "    total += 32 if pair() == (7, true);\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 63);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_evaluates_tuple_comparisons_in_order() {
    let code = compile_and_run(concat!(
        "fn log(*mut i32 trace, i32 v) -> i32 {\n",
        "    *trace = *trace * 10 + v;\n",
        "    return v;\n",
        "}\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    var i32 trace = 0;\n",
        "    let *mut i32 p = @trace;\n",
        "    var u8 total = 0;\n",
        "    total += 1 unless (log(p, 1), log(p, 2)) == (log(p, 3), log(p, 4));\n",
        "    total += 2 if trace == 1234;\n",
        "    trace = 0;\n",
        "    total += 4 unless (log(p, 5), log(p, 6)) != (log(p, 5), log(p, 6));\n",
        "    total += 8 if trace == 5656;\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 15);
}

#[test]
fn unassigned_named_result_is_a_flow_error() {
    let diagnostic = single_json_diagnostic(
        "check",
        concat!(
            "fn f(bool c) -> i32 q, i32 r { q = 1; if c { r = 2; } return; }\n",
            "#[entry] fn main() { let i32 a, i32 b = f(true); }\n",
        ),
    );
    let message = diagnostic["message"].as_str().expect("message");
    assert!(
        message.contains("named result `r` is not assigned on every path"),
        "{diagnostic}"
    );
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_exact_casts() {
    let code = compile_and_run(concat!(
        "// stdout: 200\n",
        "from std import print;\n",
        "#[entry] fn main() -> u8 {\n",
        "    return 1 unless to_u8(255) == 255;\n",
        "    return 2 unless widen(-1) == -1;\n",
        "    return 3 unless to_int(-7.0) == -7;\n",
        "    return 4 unless to_f32(16777216) == 16777216.0;\n",
        "    return 5 unless narrow(0.5) == 0.5;\n",
        "    let u64 x = 12;\n",
        "    let *u64 px = @x;\n",
        "    let *u8 p = (px as usize) as *u8;\n",
        "    return 6 unless *(p as *u64) == 12;\n",
        "    let i32 total = 300;\n",
        "    print(u8.checked(total - 100) as i128);\n",
        "    return 0;\n",
        "}\n",
        "fn to_u8(i32 n) -> u8 { return u8.checked(n); }\n",
        "fn widen(i8 n) -> i64 { return n as i64; }\n",
        "fn to_int(f64 x) -> i32 { return x as i32; }\n",
        "fn to_f32(i64 n) -> f32 { return n as f32; }\n",
        "fn narrow(f64 x) -> f32 { return x as f32; }\n",
    ));
    assert_eq!(code, 0);
}

/// A cast the target type cannot represent exactly traps at runtime, also
/// when its operand is unknown at compile time.
#[cfg(all(feature = "llvm-backend", unix))]
#[test]
fn lossy_casts_trap_at_runtime() {
    let helpers = concat!(
        "fn to_u8(i32 n) -> u8 { return u8.checked(n); }\n",
        "fn to_int(f64 x) -> i32 { return x as i32; }\n",
        "fn to_uint(f64 x) -> u32 { return x as u32; }\n",
        "fn to_f32(i64 n) -> f32 { return n as f32; }\n",
        "fn to_f64(u64 n) -> f64 { return n as f64; }\n",
        "fn narrow(f64 x) -> f32 { return x as f32; }\n",
        "fn nan() -> f64 { let f64 zero = 0.0; return zero / zero; }\n",
        "fn half_to_i32(f16 x) -> i32 { return x as i32; }\n",
        "fn to_i256(f32 x) -> i256 { return x as i256; }\n",
        "fn to_f16(i32 n) -> f16 { return n as f16; }\n",
        "fn neg_inf() -> f16 { let f16 zero = 0.0; return -1.0 / zero; }\n",
        "fn neg_inf32() -> f32 { let f32 zero = 0.0; return -1.0 / zero; }\n",
    );
    for call in [
        "to_u8(-1)",
        "to_u8(256)",
        "to_int(2.5)",
        "to_int(nan())",
        "to_int(2147483648.0)",
        "to_int(-2147483649.0)",
        "to_uint(-1.0)",
        "to_f32(16777217)",
        "to_f64(18446744073709551615)",
        "narrow(0.1)",
        "narrow(1.0e300)",
        // The integer bounds are infinite in the float type.
        "half_to_i32(neg_inf())",
        "to_i256(neg_inf32())",
        // -65536 rounds to `-inf` in `f16`.
        "to_f16(-65536)",
    ] {
        let status = run_status(&format!(
            "#[entry] fn main() -> u8 {{ {call}; return 0; }}\n{helpers}"
        ));
        assert!(status.code().is_none(), "`{call}` should trap: {status:?}");
    }
    for call in [
        "to_int(-2147483648.0)",
        "to_uint(-0.0)",
        "to_uint(4294967295.0)",
        "narrow(nan())",
        "to_f16(-65504)",
    ] {
        let status = run_status(&format!(
            "#[entry] fn main() -> u8 {{ {call}; return 0; }}\n{helpers}"
        ));
        assert_eq!(status.code(), Some(0), "`{call}` should not trap");
    }
}

/// Every relocation model links and runs, including code LLVM lowers to
/// absolute addressing in non-PIC mode (the wide `fptosi` of `f32 as i256`
/// reads a constant-pool table), which cannot go into a PIE.
#[cfg(all(feature = "llvm-backend", target_os = "linux"))]
#[test]
fn every_relocation_model_links_and_runs() {
    let src = concat!(
        "#[entry] fn main() -> u8 { return u8.checked(to_i256(three())) + 4; }\n",
        "fn to_i256(f32 x) -> i256 { return x as i256; }\n",
        "fn three() -> f32 { let f32 t = 3.0; return t; }\n",
    );
    for model in ["static", "pic", "pie", "dynamic-no-pic"] {
        for opt in ["0", "3"] {
            let status = run_status_with(src, &["--relocation-model", model, "-O", opt]);
            assert_eq!(status.code(), Some(7), "{model} at -O{opt}");
        }
    }
    assert_eq!(run_status(src).code(), Some(7), "default relocation model");
}

/// Casts between floats and integers wider than 128 bits compile and run on
/// every platform. LLVM 22 could not lower them on AArch64 (macOS) and
/// aborted; LLVM 23 expands them on every target. The values are exact, so
/// no cast traps, and they pass through parameters so `-O0` keeps every
/// conversion.
#[cfg(feature = "llvm-backend")]
#[test]
fn wide_float_int_casts_compile_and_run() {
    let src = concat!(
        "#[entry]\n",
        "fn main() -> u8\n",
        "{\n",
        "    let f64 big = pow2(200);\n",
        "    let i256 one = 1;\n",
        "    let i256 n = f64_to_i256(-big);\n",
        "    return 1 unless n == -(one << 200);\n",
        "    return 2 unless i256_to_f64(n) == -big;\n",
        "    let u256 unsigned_one = 1;\n",
        "    return 3 unless f64_to_u256(big) == unsigned_one << 200;\n",
        "    return 4 unless u256_to_f64(f64_to_u256(big)) == big;\n",
        "    return 5 unless f32_to_i256(-3.0) == -3;\n",
        "    return 6 unless i256_to_f32(-3) == -3.0;\n",
        "    let i129 small_one = 1;\n",
        "    return 7 unless f64_to_i129(pow2(127)) == small_one << 127;\n",
        "    return 8 unless i129_to_f64(small_one << 127) == pow2(127);\n",
        "    return 0;\n",
        "}\n",
        "fn pow2(i32 k) -> f64\n",
        "{\n",
        "    var f64 r = 1.0;\n",
        "    var i32 i = 0;\n",
        "    while i < k { r *= 2.0; i++; }\n",
        "    return r;\n",
        "}\n",
        "fn f64_to_i256(f64 x) -> i256 { return x as i256; }\n",
        "fn i256_to_f64(i256 n) -> f64 { return n as f64; }\n",
        "fn f64_to_u256(f64 x) -> u256 { return x as u256; }\n",
        "fn u256_to_f64(u256 n) -> f64 { return n as f64; }\n",
        "fn f32_to_i256(f32 x) -> i256 { return x as i256; }\n",
        "fn i256_to_f32(i256 n) -> f32 { return n as f32; }\n",
        "fn f64_to_i129(f64 x) -> i129 { return x as i129; }\n",
        "fn i129_to_f64(i129 n) -> f64 { return n as f64; }\n",
    );
    for opt in ["0", "3"] {
        let status = run_status_with(src, &["-O", opt]);
        assert_eq!(status.code(), Some(0), "-O{opt}: failed check (exit code)");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_structs() {
    // Each check adds a distinct bit when it holds.
    let code = compile_and_run(concat!(
        "struct Point { i32 x; i32 y; }\n",
        "struct Line { Point from; (Point, i32) end; }\n",
        "struct Node { i32 value; *Node next; }\n",
        "struct Empty {}\n",
        "fn flip(Point p) -> Point { return Point(y = p.x, x = p.y); }\n",
        "fn bump(&mut Point p) { p.x += 10; }\n",
        "fn log(*mut i32 trace, i32 v) -> i32 {\n",
        "    *trace = *trace * 10 + v;\n",
        "    return v;\n",
        "}\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    var u8 total = 0;\n",
        "    // Fields may be given in any order.\n",
        "    let Point p = Point(y = 2, x = 1);\n",
        "    total += 1 if p.x == 1 and p.y == 2;\n",
        "    // A struct is copied when passed and returned.\n",
        "    let Point q = flip(p);\n",
        "    total += 2 if q == Point(x = 2, y = 1) and p != q and p == Point(x = 1, y = 2);\n",
        "    // Fields are places, also nested and through a reference.\n",
        "    var Line l = Line(from = p, end = (q, 7));\n",
        "    l.from.x = 5;\n",
        "    l.end.0.y += 4;\n",
        "    l.end.1++;\n",
        "    bump(@l.from);\n",
        "    total += 4 if l.from.x == 15 and l.end.0.y == 5 and l.end.1 == 8 and p.x == 1;\n",
        "    // A struct may point to its own type.\n",
        "    let Node tail = Node(value = 30, next = @0x0);\n",
        "    let Node first = Node(value = 12, next = @tail);\n",
        "    total += 8 if (*first.next).value + first.value == 42;\n",
        "    // Values are computed in the order they are written.\n",
        "    var i32 trace = 0;\n",
        "    var Point t = Point(y = log(@trace, 1), x = log(@trace, 2));\n",
        "    total += 16 if trace == 12 and t.x == 2 and t.y == 1;\n",
        "    // Fields swap in parallel, and empty structs are all equal.\n",
        "    t.x, t.y = t.y, t.x;\n",
        "    let Empty e = Empty();\n",
        "    total += 32 if t == Point(x = 1, y = 2) and e == Empty();\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 63);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_methods() {
    // Each check adds a distinct bit when it holds.
    let code = compile_and_run(concat!(
        "struct Counter { i32 n; }\n",
        "impl Counter {\n",
        "    fn zero() -> Counter { return Counter(n = 0); }\n",
        "    fn bump(&mut self) { self.n += 1; }\n",
        "    fn add(&mut self, i32 amount) { self.n += amount; }\n",
        "    fn bumped(self) -> Counter { var Counter copy = self; copy.n += 1; return copy; }\n",
        "    fn get(self) -> i32 { return self.n; }\n",
        "    fn twice(&mut self) { self.bump(); self.bump(); }\n",
        "}\n",
        "impl Counter {\n",
        "    fn area(self) -> i32 { return self.n * self.n; }\n",
        "}\n",
        "fn area(i32 n) -> i32 { return n + 1; }\n",
        "fn bump_through(&mut Counter c) { c.bump(); }\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    var u8 total = 0;\n",
        "    // A `&mut self` method changes the value it is called on.\n",
        "    var Counter c = Counter.zero();\n",
        "    c.bump();\n",
        "    c.twice();\n",
        "    total += 1 if c.get() == 3;\n",
        "    // A `self` method works on a copy.\n",
        "    let Counter d = c.bumped();\n",
        "    total += 2 if c.n == 3 and d.n == 4;\n",
        "    // The argument is read before the method changes the receiver.\n",
        "    c.add(c.n);\n",
        "    total += 4 if c.n == 6;\n",
        "    // Through a reference and a pointer.\n",
        "    bump_through(@c);\n",
        "    let *mut Counter p = @c;\n",
        "    (*p).bump();\n",
        "    total += 8 if c.n == 8;\n",
        "    // On a value that is no variable.\n",
        "    total += 16 if Counter.zero().bumped().bumped().get() == 2;\n",
        "    // A method and a function may share a name.\n",
        "    total += 32 if c.area() == 64 and area(8) == 9;\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 63);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_properties() {
    // Each check adds a distinct bit when it holds.
    let code = compile_and_run(concat!(
        "struct Rect { i32 width; i32 height; }\n",
        "impl Rect {\n",
        "    i32 area { return self.width * self.height; }\n",
        "    i32 perimeter { return 2 * (self.width + self.height); }\n",
        "    bool square { return self.width == self.height; }\n",
        "    Rect flipped { return Rect(width = self.height, height = self.width); }\n",
        "    i32 double_area { return self.area * 2; }\n",
        "    fn scaled(self, i32 k) -> Rect {\n",
        "        return Rect(width = self.width * k, height = self.height * k);\n",
        "    }\n",
        "    fn scale(&mut self, i32 k) { self.width *= k; self.height *= k; }\n",
        "    fn unit() -> Rect { return Rect(width = 1, height = 1); }\n",
        "}\n",
        "fn area_of(&Rect r) -> i32 { return r.area; }\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    var u8 total = 0;\n",
        "    var Rect r = Rect(width = 3, height = 4);\n",
        "    total += 1 if r.area == 12 and r.perimeter == 14 and not r.square;\n",
        "    // A property follows the fields it reads.\n",
        "    r.width = 5;\n",
        "    total += 2 if r.area == 20 and r.double_area == 40;\n",
        "    // On a value that is no variable, and chained.\n",
        "    total += 4 if Rect.unit().area == 1 and Rect.unit().scaled(3).area == 9;\n",
        "    total += 8 if r.flipped.width == 4 and r.flipped.flipped == r;\n",
        "    // The argument is read before the method changes the receiver.\n",
        "    r.scale(r.area);\n",
        "    total += 16 if r.width == 100 and r.height == 80;\n",
        "    // Through a reference and a pointer.\n",
        "    let *Rect p = @r;\n",
        "    total += 32 if area_of(@r) == 8000 and (*p).area == 8000 and Rect.unit().square;\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 63);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_deep_trees_of_empty_structs() {
    // `S40` has no data, but its fields written out are a tree of 2^40
    // leaves. Building, passing, comparing, and reading it must not cost
    // one step per leaf in the compiler. Each `make` calls the one below
    // once, so that the program itself runs 40 calls, not 2^40.
    let mut source = String::from("struct S0 {}\nimpl S0 { fn make() -> S0 { return S0(); } }\n");
    for level in 1..=40 {
        let inner = level - 1;
        source.push_str(&format!(
            "struct S{level} {{ S{inner} a; S{inner} b; }}\n\
             impl S{level} {{ fn make() -> S{level} {{ \
                 var S{inner} half = S{inner}.make(); \
                 return S{level}(a = half, b = half); }} }}\n"
        ));
    }
    source.push_str(concat!(
        "struct Tagged { S40 nothing; i32 tag; }\n",
        "fn same(S40 a, S40 b) -> bool { return a == b; }\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    var S40 x = S40.make();\n",
        "    return 1 unless same(x, x);\n",
        "    let S39 inner = x.b;\n",
        "    x.a = inner;\n",
        "    return 2 unless x.a.b == inner.b;\n",
        "    var Tagged t = Tagged(nothing = x, tag = 7);\n",
        "    t.nothing.a.a = x.b.b;\n",
        "    return 3 unless t.tag == 7 and t == Tagged(nothing = S40.make(), tag = 7);\n",
        "    return 0;\n",
        "}\n",
    ));
    assert_eq!(compile_and_run(&source), 0);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn backend_runs_shared_type_declarations() {
    let code = compile_and_run(concat!(
        "fn pair() -> i32, i32 { return 3, 4; }\n",
        "#[entry]\n",
        "fn main() -> u8 {\n",
        "    var u8 total = 0;\n",
        "    var i32 a, b = 1, 2;\n",
        "    total += 1 if a + b == 3;\n",
        "    var i32 x, y = pair();\n",
        "    total += 2 if x == 3 and y == 4;\n",
        "    var u8 small, (i64 big, wide), _, fourth = 1, (2, 3), 9, 4;\n",
        "    total += 4 if small + fourth == 5 and big + wide == 5;\n",
        "    var [2]u8 row, copy = [1, 2], [3, 4];\n",
        "    row[0] = 9;\n",
        "    total += 8 if row == [9, 2] and copy == [3, 4];\n",
        "    return total;\n",
        "}\n",
    ));
    assert_eq!(code, 15);
}

/// The exit code of a program whose entry function has the body `body`,
/// which must be the same with and without optimization.
#[cfg(feature = "llvm-backend")]
#[track_caller]
fn main_exit(body: &str) -> i32 {
    main_exit_with("", body)
}

/// [`main_exit`] for a program that also has the items `items`.
#[cfg(feature = "llvm-backend")]
#[track_caller]
fn main_exit_with(items: &str, body: &str) -> i32 {
    let source = format!("{items}\n#[entry] fn main() -> u8 {{ {body} }}");
    let plain = compile_and_run(&source);
    let optimized = run_status_with(&source, &["-O", "3"])
        .code()
        .expect("process exited with a code");
    assert_eq!(plain, optimized, "-O 3 changes the result of: {body}");
    plain
}

#[cfg(feature = "llvm-backend")]
#[test]
fn repeat_runs() {
    for (body, expected) in [
        ("var u8 s = 0; repeat 10 { s += 1; } return s;", 10),
        ("var u8 s = 0; repeat 0 { s += 1; } return s;", 0),
        (
            "let i32 n = -5; var u8 s = 0; repeat n { s += 1; } return s;",
            0,
        ),
        (
            "var u8 s = 0; var u8 k = 0; repeat 6 { k += 1; continue if k > 4; s += 1; } return s;",
            4,
        ),
        (
            "var u8 s = 0; repeat 9 { s += 1; break if s == 3; } return s;",
            3,
        ),
        (
            "var u8 n = 3; var u8 s = 0; repeat n { n = 9; s += 1; } return s;",
            3,
        ),
        (
            "var u8 s = 0; repeat 3 { repeat 4 { s += 1; } } return s;",
            12,
        ),
    ] {
        assert_eq!(main_exit(body), expected, "{body}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_range_runs() {
    for (body, expected) in [
        (
            "var u8 s = 0; for u8 i in 0 until 5 { s += i; } return s;",
            10,
        ),
        ("var u8 s = 0; for u8 i in 0 to 5 { s += i; } return s;", 15),
        // Two literal bounds give the direction: 5, 4, 3, 2, 1.
        (
            "var u8 s = 0; for u8 i in 5 to 1 { s = s * 2 + i; } return s;",
            129,
        ),
        (
            "var u8 s = 0; for u8 i in 5 until 1 { s += 1; } return s;",
            4,
        ),
        // Runtime bounds count up: a start past the end is an empty loop.
        (
            "let u8 a = 5; let u8 b = 1; var u8 s = 0; for i in a to b { s += 1; } return s;",
            0,
        ),
        (
            "let u8 a = 5; let u8 b = 1; var u8 s = 0; for i in a to b by -1 { s += 1; } return s;",
            5,
        ),
        // The whole range of a type, without trapping or wrapping.
        (
            "var u8 s = 0; for u8 i in 0 to 255 { s = i; } return s;",
            255,
        ),
        (
            "var u8 s = 0; for u8 i in 255 to 0 { s += 1 if i < 3; } return s;",
            3,
        ),
        (
            "var u8 s = 0; for i8 i in -128 to 127 { s += 1 if i == 0; } return s;",
            1,
        ),
        (
            "var u8 s = 0; for u8 i in 255 to 255 { s += 1; } return s;",
            1,
        ),
        (
            "var u8 s = 0; for u8 i in 0 until 0 { s += 1; } return s;",
            0,
        ),
        ("var u8 s = 0; for u0 i in 0 to 0 { s += 1; } return s;", 1),
        ("var u8 s = 0; for i1 i in -1 to 0 { s += 1; } return s;", 2),
        (
            "var u8 s = 0; for u8 i in 0 to 9 { continue if i % 2 == 0; s += 1; } return s;",
            5,
        ),
        (
            "var u8 s = 0; for u8 i in 0 to 9 { break if i == 4; s += 1; } return s;",
            4,
        ),
        // The bounds are read once.
        (
            "var u8 n = 3; var u8 s = 0; for i in 0 until n { n = 9; s += 1; } return s;",
            3,
        ),
        (
            "let u8 i = 4; var u8 s = 0; for j in 0 until i { for j in 0 until j { s += 1; } } return s;",
            6,
        ),
        (
            "var u8 s = 0; for u8 _ in 0 until 7 { s += 1; } return s;",
            7,
        ),
    ] {
        assert_eq!(main_exit(body), expected, "{body}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_bounds_evaluated_once_in_order() {
    let items = "fn first(*mut u8 log) -> u8 { *log = *log * 10 + 1; return 2; }
                 fn second(*mut u8 log) -> u8 { *log = *log * 10 + 2; return 5; }";
    let body = "var u8 log = 0; var u8 n = 0;
                for i in first(@log) to second(@log) { n += 1; }
                return log if n == 4 else 0;";
    assert_eq!(main_exit_with(items, body), 12);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_return_inside() {
    let items = "fn find(u8 target) -> u8 {
                     for u8 i in 0 to 9 { for u8 j in 0 to 9 { return i * 10 + j if i * j == target; } }
                     return 255;
                 }";
    assert_eq!(main_exit_with(items, "return find(12);"), 26);
    assert_eq!(main_exit_with(items, "return find(97);"), 255);
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_stepped_range_runs() {
    for (body, expected) in [
        (
            "var u8 s = 0; for u8 i in 0 until 10 by 4 { s += i; } return s;",
            12,
        ),
        (
            "var u8 s = 0; for u8 i in 0 to 8 by 4 { s += i; } return s;",
            12,
        ),
        (
            "var u8 s = 0; for u8 i in 0 until 8 by 4 { s += i; } return s;",
            4,
        ),
        // The step never leaves the type: 250, 253.
        (
            "var u8 s = 0; for u8 i in 250 to 255 by 3 { s += 1; } return s;",
            2,
        ),
        (
            "var u8 s = 0; for u8 i in 0 to 3 by 10 { s += 1; } return s;",
            1,
        ),
        (
            "var u8 s = 0; for u8 i in 0 to 255 by 255 { s += 1; } return s;",
            2,
        ),
        // 10, 7, 4, 1.
        (
            "var u8 s = 0; for u8 i in 10 to 0 by -3 { s = s * 2 + 1; } return s;",
            15,
        ),
        (
            "var u8 s = 0; for u8 i in 10 until 1 by -3 { s += 1; } return s;",
            3,
        ),
        // -128, -28, 72 and back: the distance between the bounds does not
        // fit the type.
        (
            "var u8 s = 0; for i8 i in -128 to 127 by 100 { s += 1; } return s;",
            3,
        ),
        (
            "var u8 s = 0; for i8 i in 127 to -128 by -100 { s += 1; } return s;",
            3,
        ),
        (
            "var u8 s = 0; for i8 i in -128 until 127 by 127 { s += 1; } return s;",
            3,
        ),
        (
            "var u8 s = 0; for u8 i in 0 to 20 by 5 { continue if i == 10; s += 1; } return s;",
            4,
        ),
        // Runtime bounds count up, so a start past the end is empty.
        (
            "let u8 a = 9; let u8 b = 2; var u8 s = 0; for i in a until b by 2 { s += 1; } return s;",
            0,
        ),
        (
            "let i32 a = -9; let i32 b = 9; var u8 s = 0; for i in a to b by 6 { s += 1; } return s;",
            4,
        ),
    ] {
        assert_eq!(main_exit(body), expected, "{body}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_array_runs() {
    let items = "fn make(*mut u8 log) -> [3]u8 { *log += 1; return [1, 2, 3]; }
                 fn sum(&[3]u8 r) -> u8 { var u8 s = 0; for x in r { s += x; } return s; }";
    for (body, expected) in [
        (
            "let [4]u8 a = [1,2,3,4]; var u8 s = 0; for x in a { s += x; } return s;",
            10,
        ),
        (
            "let [0]u8 a = []; var u8 s = 7; for x in a { s += 1; } return s;",
            7,
        ),
        // Not a place: evaluated once into a temporary.
        (
            "var u8 s = 0; for u8 x in [5,6,7] { s += x; } return s;",
            18,
        ),
        (
            "var u8 log = 0; var u8 s = 0; for x in make(@log) { s += x; } return s * 10 + log;",
            61,
        ),
        (
            "let [2][2]u8 g = [[1,2],[3,4]]; var u8 s = 0;
             for row in g { for x in row { s += x; } } return s;",
            10,
        ),
        // Which array is walked is decided once, before the loop.
        (
            "let [2][2]u8 g = [[1,2],[3,4]]; var usize r = 0; var u8 s = 0;
             for x in g[r] { r = 1; s += x; } return s;",
            3,
        ),
        (
            "let [3]u8 a = [1,2,3]; let [3]u8 b = [9,9,9]; var *[3]u8 p = @a; var u8 s = 0;
             for x in *p { p = @b; s += x; } return s;",
            6,
        ),
        ("let [3]u8 a = [1,2,3]; return sum(@a);", 6),
        (
            "let [4]u8 a = [1,2,3,4]; var u8 s = 0; for x in a { break if x == 3; s += x; } return s;",
            3,
        ),
        (
            "let [4]u8 a = [1,2,3,4]; var u8 s = 0; for x in a { continue if x == 3; s += x; } return s;",
            7,
        ),
    ] {
        assert_eq!(main_exit_with(items, body), expected, "{body}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_clauses_run() {
    for (body, expected) in [
        (
            "var usize s = 0; for x in a with i { s += i; } return u8.checked(s);",
            15,
        ),
        (
            "var u8 s = 0; for x in a where x == 8 { s += 1; } return s;",
            3,
        ),
        // `i` counts every element, `k` those that passed the `where`:
        // (1, 0), (3, 1), (5, 2).
        (
            "var usize s = 0; for x in a with i where x == 8 with k { s += i * 10 + k; } return u8.checked(s);",
            93,
        ),
        (
            "var usize s = 0; for x in a where x == 8 with k where k > 0 with j { s += j + 1; } return u8.checked(s);",
            3,
        ),
        // `continue` still counts the element.
        (
            "var usize s = 0; for x in a with i { continue if x == 8; s += i; } return u8.checked(s);",
            6,
        ),
        (
            "var u8 s = 0; for x in a with i where i % 2 == 0 { break if x == 1; s += x; } return s;",
            8,
        ),
        (
            "var usize s = 0; for u8 v in 10 to 0 by -5 with n { s = s * 10 + n; } return u8.checked(s);",
            12,
        ),
        (
            "var u8 s = 0; for x in a with u8 i with i8 j { s += i + u8.checked(j); } return s;",
            30,
        ),
    ] {
        let body = format!("var [6]u8 a = [3,8,5,8,1,8]; {body}");
        assert_eq!(main_exit(&body), expected, "{body}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn with_counter_overflow() {
    // A `u8` counter holds 256 elements.
    assert_eq!(
        main_exit("var u8 s = 0; for u16 v in 0 until 256 with u8 i { s = i; } return s;"),
        255
    );
    // The 257th does not fit, with and without optimization.
    let source = "#[entry] fn main() -> u8 { for u16 v in 0 until 257 with u8 i { } return 0; }";
    for args in [&[][..], &["-O", "3"][..]] {
        let status = run_status_with(source, args);
        let trapped = if cfg!(windows) {
            status.code() == Some(0xC000_001D_u32 as i32)
        } else {
            status.code().is_none()
        };
        assert!(
            trapped,
            "{args:?}: counting past a `u8` should trap: {status:?}"
        );
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn signed_minimum_step_runs() {
    for (body, expected) in [
        // 127, -1.
        (
            "var u8 s = 0; for i8 i in 127 to -128 by -128 { s = s * 10 + 1 if i == 127; s = s * 10 + 2 if i == -1; } return s;",
            12,
        ),
        // 0, -128.
        (
            "var u8 s = 0; for i8 i in 0 to -128 by -128 { s += 1; } return s;",
            2,
        ),
        (
            "var u8 s = 0; for i8 i in 0 until -128 by -128 { s += 1; } return s;",
            1,
        ),
    ] {
        assert_eq!(main_exit(body), expected, "{body}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn tiny_with_counters() {
    // An `i0` or `u0` counter has room for exactly one element.
    for counter in ["i0", "u0"] {
        let body =
            format!("var u8 s = 0; for u8 x in 0 until 1 with {counter} n {{ s += 1; }} return s;");
        assert_eq!(main_exit(&body), 1, "{counter}");
        let source = format!(
            "#[entry] fn main() -> u8 {{ for u8 x in 0 until 2 with {counter} n {{ }} return 0; }}"
        );
        for args in [&[][..], &["-O", "3"][..]] {
            let status = run_status_with(&source, args);
            let trapped = if cfg!(windows) {
                status.code() == Some(0xC000_001D_u32 as i32)
            } else {
                status.code().is_none()
            };
            assert!(
                trapped,
                "{counter} {args:?}: a second element should trap: {status:?}"
            );
        }
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_while_runs() {
    for (array, body, expected) in [
        // Stops at the first element that fails; its body does not run.
        ("[3,8,0,5,9,9]", "for x in a while x != 0 { s += x; }", 11),
        // Never fails, or fails on the first element.
        ("[3,8,1,5,9,9]", "for x in a while x != 0 { s += x; }", 35),
        ("[0,8,1,5,9,9]", "for x in a while x != 0 { s += x; }", 0),
        // A `where` skips, a `while` stops: 2, 4, then 8 stops (9 is only skipped).
        (
            "[2,3,4,9,8,6]",
            "for x in a where x % 2 == 0 while x < 8 { s += x; }",
            6,
        ),
        // Clauses after the `while` see only elements that passed it.
        (
            "[1,5,2,7,0,9]",
            "for x in a while x != 0 where x > 2 { s += x; }",
            12,
        ),
        // A `while` on a counter: the first three elements.
        (
            "[1,2,3,4,5,6]",
            "for x in a with i while i < 3 { s += x; }",
            6,
        ),
        // A counter after the `while` counts the elements that passed it.
        (
            "[4,4,4,0,4,4]",
            "for x in a while x != 0 with k { s = u8.checked(k) + 1; }",
            3,
        ),
        // Two `while`s: the first one to fail stops the loop.
        (
            "[1,2,3,4,5,6]",
            "for x in a while x < 5 with i while i < 2 { s += x; }",
            3,
        ),
        (
            "[1,2,3,4,5,6]",
            "for x in a while x < 3 with i while i < 4 { s += x; }",
            3,
        ),
        // `continue` and `break` in the body still work.
        (
            "[1,2,3,4,5,6]",
            "for x in a while x < 6 { continue if x == 2; break if x == 4; s += x; }",
            4,
        ),
        // A `while` stops only its own loop.
        (
            "[1,2,3,4,5,6]",
            "for x in a { for u8 i in 0 to 9 while i < x { s += 1; } }",
            21,
        ),
    ] {
        let body = format!("let [6]u8 a = {array}; var u8 s = 0; {body} return s;");
        assert_eq!(main_exit(&body), expected, "{body}");
    }
    // Over ranges, both directions.
    for (body, expected) in [
        (
            "var u8 s = 0; for u16 i in 0 to 1000 while i * i < 50 { s += 1; } return s;",
            8,
        ),
        (
            "var u8 s = 0; for u8 i in 255 to 0 while i > 250 { s += 1; } return s;",
            5,
        ),
        (
            "var u8 s = 0; for u8 i in 0 until 100 by 7 while i < 30 { s += 1; } return s;",
            5,
        ),
    ] {
        assert_eq!(main_exit(body), expected, "{body}");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn for_clauses_evaluate_left_to_right() {
    // Each clause appends a digit to a log. An element that a `while` stops
    // evaluates no clause after it, and a skipped one none after its `where`.
    let items = "fn note(*mut u32 log, u32 digit, bool result) -> bool {
                     *log = *log * 10 + digit;
                     return result;
                 }";
    let body = "let [3]u8 a = [1, 2, 3]; var u32 log = 0;
                for x in a where note(@log, 1, x != 2) while note(@log, 2, x != 3) where note(@log, 3, true) { }
                return 0 if log == 123112 else 1;";
    assert_eq!(main_exit_with(items, body), 0);
}

/// Exponents only known at runtime, through parameters so `-O0` keeps the
/// loop; `-O 3` must compute the same results.
#[cfg(feature = "llvm-backend")]
#[test]
fn powers_compute_at_runtime() {
    let source = "
        fn pw(i32 b, u32 e) -> i32 { return b ** e; }
        fn wide(u64 b, u8 e) -> u64 { return b ** e; }
        fn narrow(i8 b, u1 e) -> i8 { return b ** e; }
        #[entry] fn main() -> u8 {
            if pw(3, 4) != 81 { return 1; }
            if pw(0, 0) != 1 { return 2; }
            if pw(7, 0) != 1 { return 3; }
            if pw(7, 1) != 7 { return 4; }
            if pw(-2, 3) != -8 { return 5; }
            if pw(-2, 31) != -2147483648 { return 6; }
            if wide(2, 63) != 9223372036854775808 { return 7; }
            if wide(10, 19) != 10000000000000000000 { return 8; }
            if narrow(-5, 1) != -5 { return 9; }
            if -2 ** 2 != -4 { return 10; }
            if 2 ** 3 ** 2 != 512 { return 11; }
            var i32 x = 5;
            x **= 2;
            if x != 25 { return 12; }
            let *i32 p = @x;
            if *p ** 2 != 625 { return 13; }
            return 42;
        }";
    for args in [vec![], vec!["-O", "3"]] {
        assert_eq!(run_status_with(source, &args).code(), Some(42), "{args:?}");
    }
}

/// A power that leaves its type traps at `-O0`, where overflow is checked.
#[cfg(feature = "llvm-backend")]
#[test]
fn power_overflow_traps_at_runtime() {
    for call in ["pw(2, 31)", "pw(-3, 20)", "pw(46341, 2)"] {
        let source = format!(
            "fn pw(i32 b, u32 e) -> i32 {{ return b ** e; }}
             #[entry] fn main() -> u8 {{ let i32 r = {call}; return 0; }}"
        );
        let status = run_status(&source);
        let trapped = if cfg!(windows) {
            status.code() == Some(0xC000_001D_u32 as i32)
        } else {
            status.code().is_none()
        };
        assert!(trapped, "`{call}` should trap: {status:?}");
    }
}

#[test]
fn constant_power_overflow_is_a_compile_error() {
    let diagnostic = single_json_diagnostic(
        "check",
        "fn f() -> u64 { return 2 ** 64; } #[entry] fn main() { let u64 z = f(); }",
    );
    assert_eq!(diagnostic["code"], "known-panic", "{diagnostic}");
    let message = diagnostic["message"].as_str().expect("message");
    assert!(
        message.ends_with("the result of this operation doesn't fit in `u64`"),
        "{message}"
    );
}

/// `i1`, `i0` and `u0` cannot hold `1`: odd powers of `-1` and powers of
/// `0` still work, and a result of `1` traps, and wraps with overflow checks off.
#[cfg(feature = "llvm-backend")]
#[test]
fn powers_in_types_that_cannot_hold_one() {
    let items = "fn p1(i1 b, u32 e) -> i1 { return b ** e; }
                 fn p0(u0 b, u32 e) -> u0 { return b ** e; }";
    let body = "if p1(-1, 1) != -1 { return 1; }
                if p1(-1, 3) != -1 { return 2; }
                if p1(0, 2) != 0 { return 3; }
                if p0(0, 5) != 0 { return 4; }
                return 42;";
    let source = format!("{items} #[entry] fn main() -> u8 {{ {body} }}");
    for args in [vec![], vec!["-O", "3"]] {
        assert_eq!(run_status_with(&source, &args).code(), Some(42), "{args:?}");
    }
    for (ty, call) in [("i1", "p1(-1, 2)"), ("i1", "p1(0, 0)"), ("u0", "p0(0, 0)")] {
        let source =
            format!("{items} #[entry] fn main() -> u8 {{ var {ty} r = {call}; return 0; }}");
        let checked = run_status(&source);
        assert!(
            checked.code() != Some(0),
            "`{call}` should trap: {checked:?}"
        );
        // Wrapping: `1` truncates to the type's minimum.
        assert_eq!(
            run_status_with(&source, &["-C", "overflow-checks=off"]).code(),
            Some(0),
            "{call}"
        );
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn reference_targets_pass_as_raw_pointers() {
    let items = "fn read(*u8 p) -> u8 { return *p; }\n\
        fn bump(*mut u8 p) { *p += 1; }\n\
        fn via(&u8 r) -> u8 { return read(r as *u8); }\n\
        fn twice(&mut u8 r) { bump(r as *mut u8); bump(r as *mut u8); }";
    assert_eq!(
        main_exit_with(items, "var u8 x = 40; twice(@x); return via(@x);"),
        42
    );
}

#[cfg(feature = "llvm-backend")]
#[test]
fn reference_named_results_run() {
    let items = "fn pick(bool c, &u8 a, &u8 b) -> &u8 r { r = a; if c { r = b; } return; }";
    assert_eq!(
        main_exit_with(
            items,
            "let u8 x = 1; let u8 y = 41; let &u8 r = pick(true, @x, @y); return r + x;"
        ),
        42
    );
}

#[cfg(feature = "llvm-backend")]
#[test]
fn labeled_loops_run() {
    // Counts the pairs (i, j) with j < i, skipping the rest of a row at
    // j == 3 and leaving both loops at i == 6: 0+1+2+3+3+3 = 12, then the
    // inner `for` and `repeat` add 30.
    let body = "var u8 n = 0; \
        rows: for u8 i in 0 until 10 { \
            var u8 j = 0; \
            while true { \
                continue rows if j == i or j == 3; \
                break rows if i == 6; \
                n++; j++; \
            } \
        } \
        outer: repeat 5 { cells: for u8 k in 0 until 9 { n++; continue outer if k == 5; } } \
        return n;";
    for args in [vec![], vec!["-O", "3"]] {
        let source = format!("#[entry] fn main()->u8 {{ {body} }}");
        assert_eq!(run_status_with(&source, &args).code(), Some(42));
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn reference_fields_run() {
    let items = "struct Cursor { &mut u8 at; u8 step; }\n\
        impl Cursor {\n\
            fn bump(&mut self) { self.at += self.step; }\n\
        }\n\
        fn pick(&[3]u8 a, usize i) -> &u8 { return @a[i]; }";
    // A `let` holder writes through its `&mut` field; a `var` holder also
    // reseats it.
    assert_eq!(
        main_exit_with(
            items,
            "var u8 x = 1; var u8 y = 10; let Cursor k = Cursor(at = @x, step = 0); k.at += 2; \
             var Cursor c = Cursor(at = @x, step = 4); \
             c.bump(); c.at = @y; c.bump(); c.bump(); return x + y;",
        ),
        25
    );
    // A reference returned from a reference parameter.
    assert_eq!(
        main_exit_with(
            items,
            "let [3]u8 a = [5, 6, 7]; let &u8 r = pick(@a, 2); return r;"
        ),
        7
    );
}

/// `--quiet` hides warnings, but not those `--warnings-as-errors` fails on.
#[test]
fn quiet_hides_warnings_unless_they_are_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("warn.xe");
    std::fs::write(&path, "from std import print;\n#[entry] fn main() {}\n").expect("write");
    let run = |extra: &[&str]| {
        xenonc()
            .args(["check", "--color", "never"])
            .args(extra)
            .arg(&path)
            .output()
            .expect("run xenonc")
    };
    let quiet = run(&["--quiet"]);
    assert!(quiet.status.success());
    assert_eq!(String::from_utf8_lossy(&quiet.stderr), "");
    let failing = run(&["--quiet", "--warnings-as-errors"]);
    assert!(!failing.status.success());
    let stderr = String::from_utf8_lossy(&failing.stderr);
    assert!(stderr.contains("unused import `print`"), "{stderr}");
}

/// Builds that share a folder do not share intermediate files: each
/// executable is the program it was built from.
#[cfg(feature = "llvm-backend")]
#[test]
fn parallel_builds_in_one_folder_do_not_mix() {
    let dir = tempfile::tempdir().expect("tempdir");
    for index in 0..8 {
        std::fs::write(
            dir.path().join(format!("p{index}.xe")),
            format!("#[entry] fn main() -> u8 {{ return {index}; }}\n"),
        )
        .expect("write source");
    }
    for round in 0..5 {
        std::thread::scope(|scope| {
            for index in 0..8 {
                let dir = dir.path();
                scope.spawn(move || {
                    let exe = format!("x{index}{}", std::env::consts::EXE_SUFFIX);
                    xenonc()
                        .current_dir(dir)
                        .args(["compile", &format!("p{index}.xe"), "-o", &exe])
                        // Asking for the object file as well changes nothing.
                        .args((round % 2 == 1).then_some("--emit=link,obj"))
                        .assert()
                        .success();
                    let status = std::process::Command::new(dir.join(&exe))
                        .status()
                        .expect("run the program");
                    assert_eq!(status.code(), Some(index), "round {round}");
                });
            }
        });
    }
    // The object file is that of one build, and no partial one is left.
    let mut objects = Vec::new();
    for entry in std::fs::read_dir(dir.path()).expect("read dir") {
        let name = entry.expect("entry").file_name();
        let name = name.to_string_lossy().into_owned();
        if name.contains(".o") {
            objects.push(name);
        }
    }
    assert_eq!(objects, ["out.o"]);
}

/// Builds `program.xe` in `dir` with `args`, with the system's temporary
/// folder set to an empty one; returns whether it succeeded, and what is
/// left in that folder.
#[cfg(feature = "llvm-backend")]
fn build_with_own_temp_dir(dir: &Path, args: &[&str]) -> (bool, Vec<PathBuf>) {
    let source = dir.join("program.xe");
    std::fs::write(&source, "#[entry] fn main() -> u8 { return 7; }\n").expect("write source");
    let temp = dir.join("temp");
    std::fs::create_dir_all(&temp).expect("create temp dir");
    let output = xenonc()
        .current_dir(dir)
        .envs(["TMPDIR", "TMP", "TEMP"].map(|name| (name, &temp)))
        .args(["compile", "program.xe"])
        .args(args)
        .output()
        .expect("run xenonc");
    let left = std::fs::read_dir(&temp)
        .expect("read temp dir")
        .map(|entry| entry.expect("entry").path())
        .collect();
    (output.status.success(), left)
}

#[cfg(feature = "llvm-backend")]
#[test]
fn a_linked_build_leaves_only_the_executable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (built, left) = build_with_own_temp_dir(dir.path(), &["-o", "program"]);
    assert!(built);
    assert_eq!(left, Vec::<PathBuf>::new());
    for name in ["out.o", "out.ll"] {
        assert!(!dir.path().join(name).exists(), "{name} was written");
    }
}

#[cfg(feature = "llvm-backend")]
#[test]
fn a_failed_link_leaves_no_object_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (built, left) = build_with_own_temp_dir(dir.path(), &["-o", "missing/folder/program"]);
    assert!(!built, "linking into a missing folder should fail");
    assert_eq!(left, Vec::<PathBuf>::new());
    assert!(!dir.path().join("out.o").exists());
}

/// The files `--emit` names are written next to the executable.
#[cfg(feature = "llvm-backend")]
#[test]
fn emit_keeps_the_requested_files_of_a_linked_build() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (built, left) = build_with_own_temp_dir(dir.path(), &["--emit", "link,obj,ir"]);
    assert!(built);
    assert_eq!(left, Vec::<PathBuf>::new());
    for name in ["out.o", "out.ll"] {
        assert!(dir.path().join(name).is_file(), "{name} is missing");
    }
}

/// Runs `src` at `-O 0` and `-O 3`, expecting the stdout its `// stdout:`
/// lines give and exit code 0.
#[cfg(feature = "llvm-backend")]
fn prints_at_every_level(src: &str) {
    for level in ["0", "3"] {
        assert_eq!(compile_and_run_with(src, &["-O", level]), 0, "-O {level}");
    }
}

/// `a and b` evaluates `b` only if `a` is true, `a or b` only if `a` is
/// false, and `xor` always both, wherever they are used.
#[cfg(feature = "llvm-backend")]
#[test]
fn and_or_evaluate_the_right_side_only_when_needed() {
    prints_at_every_level(concat!(
        "// stdout: 1\n// stdout: 1\n// stdout: 2\n// stdout: 1\n// stdout: 2\n",
        "// stdout: 1\n// stdout: 1\n// stdout: 2\n// stdout: 100\n",
        // Nested: 1, 3 then 1, 2.
        "// stdout: 1\n// stdout: 3\n// stdout: 101\n",
        "// stdout: 1\n// stdout: 2\n// stdout: 102\n",
        "from std import print;\n",
        "fn say(i32 n, bool result) -> bool { print(n as i128); return result; }\n",
        "#[entry] fn main() {\n",
        "    let bool a = say(1, false) and say(2, true);\n",
        "    let bool b = say(1, true) and say(2, true);\n",
        "    let bool c = say(1, false) or say(2, true);\n",
        "    let bool d = say(1, true) or say(2, true);\n",
        "    let bool e = say(1, true) xor say(2, true);\n",
        "    if not a and b and c and d and not e { print(100); }\n",
        "    if say(1, false) and say(2, true) or say(3, true) { print(101); }\n",
        "    if say(1, false) or not (say(2, false) and say(3, true)) { print(102); }\n",
        "}\n",
    ));
}

#[cfg(feature = "llvm-backend")]
#[test]
fn and_or_guard_what_follows_them() {
    prints_at_every_level(concat!(
        "// stdout: ok\n// stdout: 1\n// stdout: 2\n// stdout: 3\n// stdout: 4\n",
        "// stdout: 5\n// stdout: 2\n// stdout: 3\n",
        "from std import print;\n",
        "fn before(usize j) { if j > 0 and j - 1 > 5 { print(\"x\"); } print(\"ok\"); }\n",
        "fn three(*i32 p, bool valid) -> bool { return valid and *p == 3; }\n",
        "fn sort([]mut i32 a) {\n",
        "    for usize i in 0 until a.length {\n",
        "        var usize j = i;\n",
        "        while j > 0 and a[j - 1] > a[j] {\n",
        "            a[j - 1], a[j] = a[j], a[j - 1];\n",
        "            j -= 1;\n",
        "        }\n",
        "    }\n",
        "}\n",
        "fn find([]i32 a, i32 x) -> usize {\n",
        "    var usize i = 0;\n",
        "    while i < a.length and a[i] != x { i += 1; }\n",
        "    return i;\n",
        "}\n",
        "#[entry] fn main() {\n",
        "    before(0);\n",
        "    if three(@0x0, false) { print(\"x\"); }\n",
        "    var [5]i32 a = [4, 2, 5, 1, 3];\n",
        "    sort(@a);\n",
        "    for i32 x in a { print(x as i128); }\n",
        "    print(find(@a, 3) as i128);\n",
        "    print(find(@a[0 until 3], 9) as i128);\n",
        "}\n",
    ));
}

#[cfg(feature = "llvm-backend")]
#[test]
fn and_or_short_circuit_in_every_kind_of_condition() {
    prints_at_every_level(concat!(
        "// stdout: 0\n// stdout: 1\n// stdout: 2\n// stdout: 7\n// stdout: 8\n",
        "// stdout: 9\n// stdout: 1\n",
        "from std import print;\n",
        "fn early([]i32 a) -> i32 { return 7 if a.length == 0 or a[0] == 0; return 1; }\n",
        "fn late([]i32 a) -> i32 { return 8 unless a.length > 0 and a[0] == 0; return 1; }\n",
        "#[entry] fn main() {\n",
        "    let [3]i32 a = [5, 6, 7];\n",
        "    let []i32 s = @a;\n",
        "    let []i32 none = @a[0 until 0];\n",
        "    var usize i = 0;\n",
        "    until i == s.length or s[i] > 6 { i += 1; }\n",
        "    for usize k in 0 to 3 where k < s.length and s[k] > 0 { print(k as i128); }\n",
        "    print(early(none) as i128);\n",
        "    print(late(none) as i128);\n",
        "    print(9 if none.length > 0 and none[0] == 1 or i == 2 else 10);\n",
        "    let bool value = none.length == 0 or none[0] == 1;\n",
        "    if value { print(1); }\n",
        "}\n",
    ));
}

/// The pattern of every lexer: a method moves on in the text and returns
/// the word it passed, and the words stay usable.
#[cfg(feature = "llvm-backend")]
#[test]
fn a_lexer_returns_views_of_its_text() {
    prints_at_every_level(concat!(
        "// stdout: let\n// stdout: x\n// stdout: two\n// stdout: two\n// stdout: 10\n",
        "from std import print;\n",
        "struct Token { str text; usize start; }\n",
        "struct Lexer { str src; usize pos; Token last_token; }\n",
        "impl Lexer {\n",
        "    fn next(&mut self) -> Token {\n",
        "        let []u8 bytes = self.src.bytes();\n",
        "        while self.pos < bytes.length and bytes[self.pos] == 32 { self.pos += 1; }\n",
        "        let usize start = self.pos;\n",
        "        while self.pos < bytes.length and bytes[self.pos] != 32 { self.pos += 1; }\n",
        "        self.last_token = Token(text = @self.src[start until self.pos], start = start);\n",
        "        return self.last_token;\n",
        "    }\n",
        "}\n",
        "#[entry] fn main() {\n",
        "    var Lexer lexer = Lexer(src = \"let  x two\", pos = 0, last_token = Token(text = \"\", start = 0));\n",
        "    let Token a = lexer.next();\n",
        "    let Token b = lexer.next();\n",
        "    let Token c = lexer.next();\n",
        "    print(a.text); print(b.text); print(c.text);\n",
        "    print(lexer.last_token.text);\n",
        "    print(lexer.pos as i128);\n",
        "}\n",
    ));
}

/// The way ranges with `last` run, and that a slice from `last - k` checks
/// its bounds when it runs.
#[cfg(feature = "llvm-backend")]
#[test]
fn ranges_run_the_way_their_bounds_show() {
    prints_at_every_level(concat!(
        "// stdout: 543\n// stdout: 43\n// stdout: 432\n// stdout: 34\n// stdout: 345\n",
        "// stdout: 54\n// stdout: 4321\n// stdout: 4321\n// stdout: 34\n// stdout: 3210\n",
        "from std import print;\n",
        "fn show([]i32 s, usize k) {\n",
        "    var i32 n = 0;\n",
        "    for i32 x in s[last to last - 2] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for i32 x in s[last - 1 to last - 2] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for i32 x in s[last - 1 to last - 3] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for i32 x in s[last - 2 to last - 1] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for i32 x in s[last - k to last] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for i32 x in s[last until last - k] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for i32 x in s[last - 1 to 0] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for i32 x in s[last - 1 to k - 2 by -1] { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    let []i32 t = @s[last - 2 to k + 1];\n",
        "    for i32 x in t { n = n * 10 + x; } print(n as i128); n = 0;\n",
        "    for usize i in k + 1 to 0 by -1 { n = n * 10 + i32.checked(i); } print(n as i128);\n",
        "}\n",
        "#[entry] fn main() { let [5]i32 a = [1, 2, 3, 4, 5]; show(@a, 2); }\n",
    ));
    for level in ["0", "3"] {
        let status = run_status_with(
            "fn f([]i32 s, usize k) -> usize { let []i32 t = @s[last - 1 to k]; return t.length; }\n\
             #[entry] fn main() { let [5]i32 a = [1, 2, 3, 4, 5]; f(@a, 1); }\n",
            &["-O", level],
        );
        assert!(!status.success(), "`3 to 1` is out of range");
    }
}

/// Each element is evaluated once, in order, whatever the array is stored
/// in, and an array its own value may read is not built over what it reads.
#[cfg(feature = "llvm-backend")]
#[test]
fn arrays_are_built_element_by_element() {
    prints_at_every_level(concat!(
        "// stdout: 4321\n// stdout: 4\n// stdout: 7\n// stdout: 5\n// stdout: 76\n",
        "// stdout: 8\n// stdout: 9410\n// stdout: 1202\n// stdout: 13579\n",
        "// stdout: 123\n// stdout: 210\n// stdout: 111\n// stdout: 222\n// stdout: 444\n",
        "// stdout: 0\n// stdout: -3\n// stdout: -3\n// stdout: 255\n// stdout: 3\n",
        "// stdout: -1\n// stdout: 2\n// stdout: 9\n// stdout: 9\n",
        "from std import print;\n",
        "struct P { u8 a; i32 b; }\n",
        "struct Buffer { [100]u8 data; u32 length; }\n",
        "fn next(&mut i32 count) -> i32 { count += 1; return count; }\n",
        "fn show([]i32 s) {\n",
        "    var i32 n = 0;\n",
        "    for i32 x in s[last to 0] { n = n * 10 + x; }\n",
        "    print(n as i128);\n",
        "}\n",
        "fn squares() -> [4]i32 { return [n * n for i32 n in 0 until 4]; }\n",
        "fn first(*[3]i32 p) -> i32 { return (*p)[0]; }\n",
        "fn fill(&mut [3]i32 p) { p = [p[0] * 2 repeat 3]; }\n",
        "#[entry] fn main() {\n",
        "    var i32 count = 0;\n",
        "    let [4]i32 a = [next(@count) repeat 4]; show(@a); print(count as i128);\n",
        "    let [3][3]i32 sevens = [[7 repeat 3] repeat 3]; print(sevens[2][1] as i128);\n",
        "    let (i32, [2]i32, i32) t = (next(@count), [next(@count) repeat 2], next(@count));\n",
        "    print(t.0 as i128); show(@t.1); print(t.2 as i128);\n",
        "    let [4]i32 q = squares(); show(@q);\n",
        "    let [2][3]i32 grid = [[n + 100 * m for i32 n in 0 until 3] for i32 m in 6 to 12 by 6];\n",
        "    print(grid[1][2] as i128);\n",
        "    let [5]i32 down = [n for i32 n in 9 to 1 by -2]; show(@down);\n",
        // Its own elements, read before they are written over.
        "    var [3]i32 v = [1, 2, 3];\n",
        "    v = [v[last - i] for i32 _ in v with usize i]; show(@v);\n",
        "    v = [n for i32 n in 0 until 3]; show(@v);\n",
        "    v = [first(@v) + 1 repeat 3]; show(@v);\n",
        "    fill(@v); show(@v); fill(@v); show(@v);\n",
        "    let [0]i32 none = [0 repeat 0]; print(none.length as i128);\n",
        "    let [40000]i32 big = [-3 repeat 40000];\n",
        "    print(big[0] as i128); print(big[39999] as i128);\n",
        "    let Buffer b = Buffer(length = 3, data = [255 repeat 100]);\n",
        "    print(b.data[99] as i128); print(b.length as i128);\n",
        "    let [2]P ps = [P(b = -1, a = 1) repeat 2]; print(ps[1].b as i128);\n",
        "    let [2]str names = [\"ab\" repeat 2]; print(names[1].length as i128);\n",
        "    for u8 x in [9 repeat 2] { print(x as i128); }\n",
        "}\n",
    ));
}

/// `T.checked` traps on what `T` does not hold, `T.truncate` keeps the low
/// bits, and `as` between integers and from `bool` never fails.
#[cfg(feature = "llvm-backend")]
#[test]
fn integer_conversions_run() {
    prints_at_every_level(concat!(
        "// stdout: 200\n// stdout: -56\n// stdout: 44\n// stdout: 255\n// stdout: 4294967295\n",
        "// stdout: -1\n// stdout: 1023\n// stdout: -512\n// stdout: 0\n// stdout: 5\n",
        "// stdout: 18446744073709551615\n// stdout: -128\n// stdout: 1\n// stdout: 0\n",
        "// stdout: 1\n// stdout: 7\n// stdout: 18446744073709551615\n// stdout: 44\n",
        "from std import print;\n",
        "fn id(i32 x) -> i32 { return x; }\n",
        "fn low(i32 x) -> u8 { return u8.truncate(x); }\n",
        "fn minus(isize x) -> usize { return usize.truncate(x); }\n",
        // A function of that name is the user's own.
        "fn truncate(i32 x) -> i32 { return 7; }\n",
        "fn flag(i32 x) -> i64 { return (x > 1) as i64; }\n",
        "fn wide(i256 x) -> i128 { return i128.truncate(x); }\n",
        "#[entry] fn main() {\n",
        "    print(u8.checked(id(200)) as i128);\n",
        "    print(i8.truncate(id(200)) as i128);\n",
        "    print(low(300) as i128); print(low(-1) as i128);\n",
        "    print(u32.truncate(id(-1)) as i128);\n",
        "    print(i32.truncate(u32.truncate(id(-1))) as i128);\n",
        "    print(u10.truncate(id(-1)) as i128); print(i10.truncate(id(512)) as i128);\n",
        "    print(u0.truncate(id(3)) as i128); print(u8.checked(i10.checked(id(5))) as i128);\n",
        "    print(minus(-1) as i128); print(i8.truncate(id(128)) as i128);\n",
        "    print(flag(2) as i128); print(flag(1) as i128); print(true as u1 as i128);\n",
        "    print(truncate(300) as i128);\n",
        "    print(wide(18446744073709551615));\n",
        // Through a reference, as `as` reads through one, and a constant.
        "    let i32 x = 300; let &i32 r = @x; print(u8.truncate(r) as i128);\n",
        "}\n",
    ));
    for level in ["0", "3"] {
        for call in [
            "to_u8(256)",
            "to_u8(-1)",
            "to_i8(200)",
            "to_u64(-1)",
            "to_u0(1)",
        ] {
            let src = format!(
                "fn to_u8(i32 x) -> u8 {{ return u8.checked(x); }}\n\
                 fn to_i8(u8 x) -> i8 {{ return i8.checked(x); }}\n\
                 fn to_u64(i8 x) -> u64 {{ return u64.checked(x); }}\n\
                 fn to_u0(u8 x) -> u0 {{ return u0.checked(x); }}\n\
                 #[entry] fn main() {{ {call}; }}\n"
            );
            let status = run_status_with(&src, &["-O", level]);
            assert!(!status.success(), "`{call}` traps at -O {level}");
        }
    }
}

/// Every plain operator on integers traps on overflow at every
/// optimization level, and wraps only with `-C overflow-checks=off`, which
/// leaves every other check in place.
#[cfg(feature = "llvm-backend")]
#[test]
fn integer_overflow_traps_unless_turned_off() {
    let items = "fn add(u8 a, u8 b) -> u8 { return a + b; }\n\
        fn sub(u10 a, u10 b) -> u10 { return a - b; }\n\
        fn mul(i64 a, i64 b) -> i64 { return a * b; }\n\
        fn pow(i32 a, u32 b) -> i32 { return a ** b; }\n\
        fn neg(i8 a) -> i8 { return -a; }\n\
        fn add_to(u64 a, u64 b) -> u64 { var u64 x = a; x += b; return x; }\n\
        fn sub_to(usize a, usize b) -> usize { var usize x = a; x -= b; return x; }\n\
        fn mul_to(i128 a, i128 b) -> i128 { var i128 x = a; x *= b; return x; }\n\
        fn pow_to(u16 a, u8 b) -> u16 { var u16 x = a; x **= b; return x; }\n\
        fn inc(i8 a) -> i8 { var i8 x = a; x++; return x; }\n\
        fn dec(u8 a) -> u8 { var u8 x = a; x--; return x; }\n\
        fn at([]i32 s, usize i) -> i32 { return s[i]; }\n\
        fn div(i32 a, i32 b) -> i32 { return a / b; }\n";
    for (call, wrapped) in [
        ("add(200, 56)", "0"),
        ("sub(0, 1)", "1023"),
        ("mul(4611686018427387904, 2)", "-9223372036854775808"),
        ("pow(2, 31)", "-2147483648"),
        ("neg(-128)", "-128"),
        ("add_to(18446744073709551615, 2)", "1"),
        ("sub_to(1, 2)", "usize.truncate(-1 as isize)"),
        ("mul_to(170141183460469231731687303715884105727, 2)", "-2"),
        ("pow_to(256, 2)", "0"),
        ("inc(127)", "-128"),
        ("dec(0)", "255"),
    ] {
        let src = format!(
            "{items}#[entry] fn main() -> u8 {{ return 7 if {call} == {wrapped} else 1; }}"
        );
        for level in ["0", "1", "2", "3"] {
            let status = run_status_with(&src, &["-O", level]);
            assert!(
                !matches!(status.code(), Some(1 | 7)),
                "`{call}` traps at -O {level}: {status:?}"
            );
            let off = ["-O", level, "-C", "overflow-checks=off"];
            assert_eq!(
                run_status_with(&src, &off).code(),
                Some(7),
                "`{call}` at -O {level}"
            );
        }
    }
    // Turning overflow checks off keeps the others.
    for call in ["at(@a, 2)", "div(1, 0)", "u8.checked(at(@a, 0))"] {
        let src = format!(
            "{items}#[entry] fn main() -> u8 {{ let [2]i32 a = [300, 2]; {call}; return 7; }}"
        );
        for level in ["0", "3"] {
            let args = ["-O", level, "-C", "overflow-checks=off"];
            let status = run_status_with(&src, &args);
            assert_ne!(status.code(), Some(7), "`{call}` traps at -O {level}");
        }
    }
}

/// `+%`, `-%` and `*%` keep the low bits, at the edges of types of any
/// width, whatever the options.
#[cfg(feature = "llvm-backend")]
#[test]
fn wrapping_operators_wrap() {
    let mut body = String::new();
    let mut expected = String::new();
    for (ty, min, max) in [
        ("u8", "0", "255"),
        ("i8", "-128", "127"),
        ("u10", "0", "1023"),
        ("u64", "0", "18446744073709551615"),
        (
            "i128",
            "-170141183460469231731687303715884105728",
            "170141183460469231731687303715884105727",
        ),
    ] {
        body.push_str(&format!(
            "if true {{ var {ty} low = {min}; var {ty} high = {max}; var {ty} two = 2;\n\
             print((high +% 1) as i128); print((low -% 1) as i128);\n\
             print((high *% two) as i128); print((low *% high) as i128);\n\
             print((high *% high) as i128);\n\
             high +%= 1; print(high as i128); high -%= 1; print(high as i128);\n\
             high *%= 2; print(high as i128); }}\n"
        ));
        // `max * 2` is `-2`, and `max * max` is `1`.
        let signed = min != "0";
        let minus_two = if signed {
            "-2".to_owned()
        } else {
            let max: u128 = max.parse().expect("a maximum");
            (max - 1).to_string()
        };
        // `min * max` is `min` when signed (`max` is odd), and 0 otherwise.
        for line in [min, max, &minus_two, min, "1", min, max, &minus_two] {
            expected.push_str(&format!("// stdout: {line}\n"));
        }
    }
    // As `+` and `*`: the same precedence, to the left, typed alike.
    body.push_str(
        "let u8 a = 250; let u8 b = 3; print((a +% b *% 2 -% 1) as i128);\n\
         print((a -% b -% 250) as i128); print((1 +% 2 << 1) as i128);\n",
    );
    expected.push_str("// stdout: 255\n// stdout: 253\n// stdout: 6\n");
    let src = format!("{expected}from std import print;\n#[entry] fn main() {{\n{body}}}\n");
    prints_at_every_level(&src);
    let off = ["-C", "overflow-checks=off"];
    assert_eq!(compile_and_run_with(&src, &off), 0);
}

/// Every part of a large repeated value has its own constant.
#[cfg(feature = "llvm-backend")]
#[test]
fn large_repeated_values_run() {
    prints_at_every_level(concat!(
        "// stdout: 2\n// stdout: 9\n// stdout: 1\n// stdout: 3\n// stdout: -127\n",
        "from std import print;\n",
        "struct S { i8 n; [40000]i32 a; }\n",
        "#[entry] fn main() {\n",
        "    let [2]([40000]i32, i32) a = [([2 repeat 40000], 9) repeat 2];\n",
        "    print(a[1].0[39999] as i128); print(a[0].1 as i128);\n",
        "    let [2]S b = [S(a = [3 repeat 40000], n = 1) repeat 2];\n",
        "    print(b[1].n as i128); print(b[0].a[39999] as i128);\n",
        "    let [2]i8 c = [-(127) repeat 2]; print(c[1] as i128);\n",
        "}\n",
    ));
}

/// FNV-1a multiplies modulo 2^64 by design.
#[cfg(feature = "llvm-backend")]
#[test]
fn fnv_1a_with_wrapping_multiplication() {
    prints_at_every_level(concat!(
        "// stdout: 14695981039346656037\n",
        "// stdout: 12638187200555641996\n",
        "// stdout: 9625390261332436968\n",
        "from std import print;\n",
        "fn fnv(str text) -> u64 {\n",
        "    var u64 hash = 0xcbf29ce484222325;\n",
        "    for u8 byte in text.bytes() {\n",
        "        hash ^= byte as u64;\n",
        "        hash *%= 0x100000001b3;\n",
        "    }\n",
        "    return hash;\n",
        "}\n",
        "#[entry] fn main() {\n",
        "    print(fnv(\"\") as i128); print(fnv(\"a\") as i128); print(fnv(\"foobar\") as i128);\n",
        "}\n",
    ));
}

/// What the compiler computes for indices, ranges and loops does not
/// depend on the overflow mode: nothing wraps into a valid range, and no
/// range that fits traps.
#[cfg(feature = "llvm-backend")]
#[test]
fn compiler_arithmetic_does_not_depend_on_the_mode() {
    let modes = [
        &["-O", "0"][..],
        &["-O", "3"][..],
        &["-O", "0", "-C", "overflow-checks=off"][..],
        &["-O", "3", "-C", "overflow-checks=off"][..],
    ];
    let runs = concat!(
        "// stdout: 256\n// stdout: 256\n// stdout: 2\n// stdout: 52\n// stdout: 2\n",
        "// stdout: 4\n// stdout: 31\n// stdout: 0\n// stdout: 1\n",
        "from std import print;\n",
        "fn all(u8 end) -> i32 { var i32 n = 0; for u8 i in 0 to end { n += 1; } return n; }\n",
        "fn signed(i8 a, i8 b) -> i32 { var i32 n = 0; for i8 i in b to a by -1 { n += 1; } return n; }\n",
        "fn step(u64 end) -> i32 { var i32 n = 0; for u64 i in end - 5 to end by 4 { n += 1; } return n; }\n",
        "fn wide(i8 a, i8 b) -> i32 { var i32 n = 0; for i8 i in a to b by 5 { n += 1; } return n; }\n",
        "fn every([]i32 s, usize e) -> i32 { var i32 n = 0; for i32 x in s[0 to e by 3] { n += 1; } return n; }\n",
        "fn down([]i32 s, usize e) -> i32 { var i32 n = 0; for i32 x in s[last to e by -1] { n += x; } return n; }\n",
        "#[entry] fn main() {\n",
        "    print(all(255) as i128); print(signed(-128, 127) as i128);\n",
        "    print(step(18446744073709551615) as i128); print(wide(-128, 127) as i128);\n",
        "    var [4]i32 a = [1, 2, 3, 4]; print(every(@a, 3) as i128);\n",
        "    print(down(@a, 3) as i128);\n",
        "    a[0 to last] = [3, 1, 0, 0]; print((a[0] * 10 + a[1]) as i128);\n",
        "    let []i32 none = @a[4 until 4]; print(none.length as i128);\n",
        "    print(1 if a == a[0 to last] else 0);\n",
        "}\n",
    );
    for args in modes {
        assert_eq!(compile_and_run_with(runs, args), 0, "{args:?}");
    }
    // Out of range, with bounds at the end of `usize`.
    let items = "fn id(usize x) -> usize { exit(3); return x; }\n\
         fn walk([]i32 s, usize b, usize e) { for i32 x in s[b until e by -1] { exit(4); } }\n\
         fn slice([]i32 s, usize b, usize e) { let []i32 t = @s[b to e]; exit(4); }\n\
         fn list([]mut i32 s) { s[id(last), 0] = 1; }\n\
         extern fn exit(i32 code);\n";
    for call in [
        "walk(@a, 2, 18446744073709551615)",
        "slice(@a, 0, 18446744073709551615)",
        // `last` of no elements traps before the call that takes it.
        "var [0]i32 none = []; list(@none)",
    ] {
        let src = format!("{items}#[entry] fn main() {{ let [4]i32 a = [1, 2, 3, 4]; {call}; }}");
        for args in modes {
            let status = run_status_with(&src, args);
            assert!(
                !matches!(status.code(), Some(0 | 3 | 4)),
                "`{call}` traps with {args:?}: {status:?}"
            );
        }
    }
}

/// `-C` takes `overflow-checks=on` or `=off`, and nothing else silently.
#[test]
fn unknown_codegen_options_are_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("prog.xe");
    std::fs::write(&path, "#[entry] fn main() {}\n").expect("write");
    let compile = |option: &str| {
        xenonc()
            .args(["compile", path.to_str().expect("utf8 path"), "-C", option])
            .args(["--stage", "mir", "--emit", "mir", "--out-dir"])
            .arg(dir.path())
            .assert()
    };
    compile("overflow-checks=on").success();
    compile("overflow-checks=off").success();
    for (option, message) in [
        (
            "overflow-checks=of",
            "`overflow-checks` takes `on` or `off`",
        ),
        ("overflow-checks", "`overflow-checks` takes `on` or `off`"),
        ("target-cpu=native", "unknown codegen option `target-cpu`"),
    ] {
        compile(option)
            .failure()
            .stderr(predicates::str::contains(message));
    }
}

/// Overflow is a compile error with overflow checks off too, and does not
/// claim a panic.
#[test]
fn constant_overflow_is_an_error_whatever_the_option() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("prog.xe");
    std::fs::write(&path, "#[entry] fn main() { let u8 x = 200 + 100; }").expect("write");
    for checks in ["on", "off"] {
        xenonc()
            .args(["compile", path.to_str().expect("utf8 path")])
            .args(["-C", &format!("overflow-checks={checks}")])
            .assert()
            .failure()
            .stderr(predicates::str::contains("doesn't fit in `u8`: use `+%`"))
            .stderr(predicates::function::function(|text: &str| {
                !text.contains("panic at runtime")
            }));
    }
}

/// A value built in place holds its `&mut`s all at once, as any other
/// does, even if nothing reads it.
#[test]
fn a_value_built_in_place_holds_a_mut_reference_once() {
    let main = "fn k() -> u8 { return 1; }\n\
        struct S { [2]u8 z; &mut i32 a; &mut i32 b; }\n\
        #[entry] fn main() { var i32 x = 1; var i32 y = 2;";
    for value in [
        "([2]u8, &mut i32, &mut i32) a = ([0 repeat 2], @x, @x)",
        "([2]u8, &mut i32, &mut i32) a = ([k() repeat 2], @x, @x)",
        "S a = S(z = [0 repeat 2], a = @x, b = @x)",
        "[2]([2]u8, &mut i32) a = [([0 repeat 2], @x), ([0 repeat 2], @x)]",
    ] {
        let diagnostic = single_json_diagnostic("check", &format!("{main} let {value}; }}"));
        let message = diagnostic["message"].as_str().expect("message");
        let expected = "cannot borrow `x` exclusively (`&mut`) while it is already borrowed";
        assert!(message.contains(expected), "{value}: {message}");
        let distinct = value.replacen("@x", "@y", 1);
        let src = format!("{main} let {distinct}; }}");
        #[cfg(feature = "llvm-backend")]
        assert_eq!(compile_and_run(&src), 0, "{distinct}");
        #[cfg(not(feature = "llvm-backend"))]
        let _ = src;
    }
}

/// The length of an array behind a reference is a constant, but takes a
/// reference that is initialized.
#[test]
fn the_count_of_an_array_reads_what_it_is_the_length_of() {
    for value in [
        "[4]u8 a = [0 for usize n in 0 until p.length]",
        "[4]u8 a = [0 repeat p.length]",
        "[4]u8 a = [x repeat p.length]",
        "[1]u8 a = [x repeat p.length - 3]",
        "[0]u8 a = [x repeat p.length - 4]",
    ] {
        let body = format!("let u8 x = 1; let {value};");
        let src = format!("#[entry] fn main() {{ let &[4]u8 p; {body} }}");
        let diagnostic = single_json_diagnostic("check", &src);
        let message = diagnostic["message"].as_str().expect("message");
        assert!(
            message.ends_with("local `p` may be used before it is initialized"),
            "{value}: {message}"
        );
        #[cfg(feature = "llvm-backend")]
        assert_eq!(
            compile_and_run(&format!(
                "#[entry] fn main() -> u8 {{ let [4]u8 q = [1, 2, 3, 4]; let &[4]u8 p = @q; {body} \
                 for u8 e in a {{ if e > 1 {{ return 1; }} }} return 0; }}"
            )),
            0,
            "{value}"
        );
    }
}

/// Elements without data take no memory in the compiler either, and a
/// struct without data is written as nothing.
#[cfg(feature = "llvm-backend")]
#[test]
fn repeated_values_without_data() {
    let code = compile_and_run(
        "struct Z { [2]u0 a; }\n\
         struct S { Z z; i32 n; }\n\
         #[entry] fn main() -> u8 {\n\
             let [1]([1000000000]u0, i32) a = [([0 repeat 1000000000], 1) repeat 1];\n\
             let [1000000000]u0 b = [0 repeat 1000000000];\n\
             let [20000]S c = [S(z = Z(a = [0 repeat 2]), n = 7) repeat 20000];\n\
             return 7 if a[0].1 == 1 and c[19999].n == 7 else 1;\n\
         }",
    );
    assert_eq!(code, 7);
}

/// A count is computed by the compiler, and is what the program computes
/// from values it only knows when it runs. As a length, its low bits.
#[cfg(feature = "llvm-backend")]
#[test]
fn a_count_is_what_the_program_computes() {
    let mut functions = String::new();
    let mut checks = Vec::new();
    let mut check = |count: String, run: String| {
        // Each in its own function: one with them all compiles slowly.
        let index = checks.len();
        checks.push(format!(
            "fn check_{index}() -> bool {{ return [0 repeat u7.truncate({count})].length == u7.truncate({run}); }}\n"
        ));
    };
    for (ty, min, max) in [
        ("i8", i128::from(i8::MIN), i128::from(i8::MAX)),
        ("u8", 0, i128::from(u8::MAX)),
        ("i64", i128::from(i64::MIN), i128::from(i64::MAX)),
        ("u64", 0, i128::from(u64::MAX)),
    ] {
        functions.push_str(&format!("fn v_{ty}({ty} x) -> {ty} {{ return x; }}\n"));
        let width = 128 - (max - min).leading_zeros();
        let known = |x: i128| format!("({x} as {ty})");
        let run = |x: i128| format!("v_{ty}({x})");
        let fits = |x: Option<i128>| x.is_some_and(|x| min <= x && x <= max);
        for a in [min, min + 1, 1, 7, max - 1, max] {
            check(format!("~{}", known(a)), format!("~{}", run(a)));
            if fits(Some(-a)) {
                check(format!("-{}", known(a)), format!("-{}", run(a)));
            }
            for exponent in [0, 1, 2, 5] {
                if fits(a.checked_pow(exponent)) {
                    check(
                        format!("{} ** {exponent}", known(a)),
                        format!("{} ** {exponent}", run(a)),
                    );
                }
            }
            for b in [min, 0, 1, 3, max] {
                let divides = b != 0 && !(a == min && b == -1);
                let shifts = 0 <= b && b < i128::from(width);
                for (op, valid) in [
                    ("+", fits(Some(a + b))),
                    ("-", fits(Some(a - b))),
                    ("*", fits(a.checked_mul(b))),
                    ("/", divides),
                    ("%", divides),
                    ("+%", true),
                    ("-%", true),
                    ("*%", true),
                    ("&", true),
                    ("|", true),
                    ("^", true),
                    ("<<", shifts),
                    (">>", shifts),
                ] {
                    if valid {
                        check(
                            format!("({} {op} {})", known(a), known(b)),
                            format!("({} {op} {})", run(a), run(b)),
                        );
                    }
                }
            }
        }
    }
    let calls: String = (0..checks.len())
        .map(|index| format!("if not check_{index}() {{ return 1; }}\n"))
        .collect();
    let checks = checks.concat();
    let src = format!("{functions}{checks}#[entry] fn main() -> u8 {{ {calls} return 7; }}");
    assert_eq!(compile_and_run_with(&src, &["-O", "0"]), 7);
}

/// The last results that fit and the first that don't, for every way the
/// check is computed: `with.overflow` intrinsics for `*` and signed types,
/// a wider integer for unsigned `+` and `-`.
#[cfg(feature = "llvm-backend")]
#[test]
fn overflow_is_found_at_the_edges_of_each_type() {
    let mut fits = Vec::new();
    let mut traps = Vec::new();
    for width in [1_u32, 2, 7, 8, 10, 16, 32, 33, 64, 65, 128, 129, 300] {
        let max = (num_bigint::BigInt::from(1) << width) - 1;
        let half: num_bigint::BigInt = (&max + 1) / 2;
        let ty = format!("u{width}");
        fits.push((
            ty.clone(),
            format!(
                "if v({max}) + v(0) != {max} or v({half}) + v({half} - 1) != {max} \
                 or v({max}) - v({max}) != 0 or v({max}) * v(1) != {max} {{ return 1; }} return 7;"
            ),
        ));
        for expr in [
            format!("v({max}) + v(1)"),
            format!("v({half}) + v({half})"),
            "v(0) - v(1)".to_owned(),
            format!("v({max} - 1) - v({max})"),
        ] {
            traps.push((ty.clone(), expr));
        }
        if width > 1 {
            traps.push((ty.clone(), format!("v({half}) * v(2)")));
            traps.push((ty, format!("v({max}) * v({max})")));
        }

        let (ty, max, min) = (format!("i{width}"), &half - 1, -&half);
        fits.push((
            ty.clone(),
            format!(
                "if v({max}) + v({min}) != -1 or v({min}) + v({max}) != -1 \
                 or v({max}) - v({max}) != 0 or v({min}) - v({min}) != 0 or -v({max}) != -({max}) \
                 or v({max}) * v(-1) != -({max}) {{ return 1; }} return 7;"
            ),
        ));
        for expr in [
            format!("v({min}) + v(-1)"),
            format!("v({max}) - v(-1)"),
            format!("v({min}) * v(-1)"),
            format!("v({min}) * v({min})"),
            format!("-v({min})"),
        ] {
            traps.push((ty.clone(), expr));
        }
        if width > 1 {
            traps.push((ty.clone(), format!("v({max}) + v(1)")));
            traps.push((ty, format!("v({min}) - v(1)")));
        }
    }
    // One program holds every case and runs the one the environment names.
    // `rand` is never negative, which LLVM does not know: nothing is
    // computed at compile time.
    let mut src = String::from(
        "extern fn rand() -> i32;\nextern fn atoi(*u8 s) -> i32;\n\
         extern fn getenv(*u8 name) -> *u8;\n",
    );
    let mut cases = String::new();
    let traps = traps.into_iter().map(|(ty, expr)| {
        (
            ty.clone(),
            format!("let {ty} r = {expr}; return 9 if r == 0 else 8;"),
        )
    });
    let first_trap = fits.len();
    for (index, (ty, body)) in fits.into_iter().chain(traps).enumerate() {
        let body = body.replace("v(", &format!("v_{ty}("));
        src.push_str(&format!("fn case_{index}() -> u8 {{ {body} }}\n"));
        cases.push_str(&format!("if c == {index} {{ return case_{index}(); }}\n"));
        if index < first_trap {
            src.push_str(&format!(
                "fn v_{ty}({ty} x) -> {ty} {{ return 0 if rand() < 0 else x; }}\n"
            ));
        }
    }
    let count = cases.lines().count();
    // Hundreds of core dumps would take most of the time.
    let no_dump = if cfg!(target_os = "linux") {
        src.push_str("extern fn prctl(i32 option, i64 a, i64 b, i64 c, i64 d) -> i32;\n");
        "prctl(4, 0, 0, 0, 0); // PR_SET_DUMPABLE"
    } else {
        ""
    };
    src.push_str(&format!(
        "#[entry] fn main() -> u8 {{ {no_dump}\nlet [5]u8 name = [67, 65, 83, 69, 0];\n\
         let i32 c = atoi(getenv(@name[0]));\n{cases} return 2; }}"
    ));
    for level in ["0", "3"] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("edges.xe");
        std::fs::write(&path, &src).expect("write source");
        let exe = dir
            .path()
            .join(format!("edges{}", std::env::consts::EXE_SUFFIX));
        xenonc()
            .args(["compile", path.to_str().expect("utf8 path"), "-O", level])
            .args(["-o", exe.to_str().expect("utf8 path")])
            .assert()
            .success();
        for index in 0..count {
            let status = std::process::Command::new(&exe)
                .env("CASE", index.to_string())
                .status()
                .expect("run the program");
            let case = || {
                let start = format!("fn case_{index}(");
                src.lines().find(|line| line.starts_with(&start))
            };
            if index < first_trap {
                assert_eq!(status.code(), Some(7), "-O {level}: {:?}", case());
            } else {
                assert!(
                    !matches!(status.code(), Some(1 | 2 | 7 | 8 | 9)),
                    "-O {level}: {status:?} {:?}",
                    case()
                );
            }
        }
    }
}

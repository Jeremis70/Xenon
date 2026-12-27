# Compiler CLI

This page documents the currently implemented `xenonc` command-line interface.

## Command shape

`xenonc` exposes two subcommands:

- `compile`
- `check`

Both take exactly **one entry file**: the file holding the `#[entry]`
function. The other files of the program are found through its imports
(`import parser` loads `parser.xe` next to it); see
[Modules and Imports](../language/modules-and-imports.md).

```bash
xenonc compile path/to/main.xe
xenonc check path/to/main.xe
```

Several files are an error with the hint: "pass only the entry file; other
files are found through their imports (`import parser` loads
`parser.xe`)".

## Finding std

The standard library is Xenon source, read like any module. The compiler
looks for the folder holding `std.xe`:

1. `--std-dir <folder>`, if given (and nothing else);
2. otherwise the `XENON_STD_DIR` environment variable, if set (and nothing
   else);
3. otherwise `../lib/xenon` next to the `xenonc` executable, then the
   repository's `library/` folder (so `cargo run` works from a checkout).

A program that imports nothing from std never needs it. When std is needed
and not found, the error lists every place searched and how it was chosen.

## Shared options (`compile` and `check`)

- Input/session: `--std-dir`, `--crate-name`, `--crate-type`, `--edition`, `--target`, `--sysroot`, `--cfg`, `--feature`, `-I/--include`, `-L`, `--extern`, `--print`
- Pipeline: `--stage`
- Output: `--emit`, `--dep-info`
- Diagnostics: `--error-format`, `--color`, `--warnings-as-errors`, `-v/--verbose`, `-q/--quiet`
- Internal/unstable: `-Z`

## `compile`-only options

- Artifact output: `-o/--output`, `--out-dir`
- Codegen: `-O/--opt-level`, `-g/--debuginfo`, `--incremental`, `--lto`, `--code-model`, `--relocation-model`, `--jobs`, `-C`
- Link: `--linker`, `--link-arg`, `--prefer-dynamic`, `--prefer-static`

## `check`-only differences

- `check` does not expose codegen/link options.
- `check --emit` supports: `ast`, `hir`, `mir`, `metadata`, `dep-info`, `tokens`.
- `check --stage` defaults to `mir`; other check stages are not implemented.

## Current implementation status

Packages do not exist yet: `--crate-name` is "not supported yet", and
`--crate-type` accepts only `bin`. `--edition` applies to every file of
the program, std included; `2026` is the only edition. `--sysroot` and `-I` are accepted and
unused: modules are found from the entry file's folder and std from
`--std-dir`. `--warnings-as-errors` makes warnings, such as an unused import,
errors: each is reported as an error and fails the build. `--quiet` hides
warnings, but not those.

`check` type-checks input, lowers it to MIR, runs MIR flow checks, and
normalizes runtime checks without invoking LLVM. `check --emit=mir` prints
the resulting Runtime MIR. `compile` runs that same pipeline, then uses the
MIR-only LLVM backend to emit native artifacts.

The `llvm-backend` Cargo feature is enabled by default. Builds made with
`--no-default-features` retain parsing, type checking, MIR analysis, and
`check --emit=mir`, but native artifact requests fail with an explicit
feature-required diagnostic.

`compile` currently supports `--emit=link` (the default), `--emit=obj`,
`--emit=ir`, and `--emit=mir`. A linked build writes only the executable: its
object file is temporary and private to the build, so builds may run at once
in one folder. `--emit=link,obj,ir` also keeps `out.o` and `out.ll` in the
output directory. `compile --emit=mir` writes `out.mir`
without initializing the backend. The `check` command supports MIR output
and metadata's default no-op selection; other advertised check emit kinds
are not implemented yet. Native code generation currently targets the host;
explicit `--target` selection is rejected. `compile --stage` supports only
`mir` (with `--emit=mir`) and `link`; unsupported stage/emit combinations fail
with a diagnostic rather than silently continuing.

`--relocation-model` (default `pic`) selects how code generation addresses
code and data, and the linker is invoked to match: `pie` links a
position-independent executable (`-pie`), `static` and `dynamic-no-pic` link
a fixed-address one (`-no-pie`), and `pic` keeps the toolchain's default,
which position-independent code fits either way.

`-C overflow-checks=off` makes integer `+`, `-`, `*` and `**` wrap instead
of panicking (see [Overflow](../language/operators.md#overflow)); the default
is `on`, whatever `-O` is. Any other `-C` name or value is an error.

`--code-model`, `--linker`, and `--link-arg` are accepted but not applied yet.

`-o` selects the linked executable when linking. With exactly one non-link
artifact (`mir`, `ir`, or `obj`), it selects that artifact's file path; use
`--out-dir` for multiple outputs.

## Print metadata

The `--print` option can return:

- `target-list`
- `host-target`
- `sysroot`
- `code-models`
- `relocation-models`
- `codegen-options`

## Related pages

- [Build System](build-system.md)
- [Getting Started](../getting-started/installation.md)

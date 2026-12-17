# Xenon step 3b — modules: implementation plan

## Context

Today `xenonc` concatenates every file named on the command line, plus the
embedded prelude (`prelude.xe` + `prelude_io_{posix,windows}.xe`), into one
source string, and parses it as a single program. Spans are byte offsets into
that combined string, so errors outside the first file are reported against the
wrong file. Name resolution is one global namespace (`GlobalCtxt::by_name`,
`StructItems::ids`), plus a "prelude-private" side table (`private_by_name`,
`is_prelude`). There is no `pub`, `import`, `from` or `export` keyword, no path
syntax in types, and no warnings.

Step 3b replaces this with real modules: one entry file, imports followed from
it, per-file scopes, `pub`/API-file visibility, `*` imports, a `std` written in
Xenon files on disk, and module-qualified mangling. Every later step (slices,
strings, std, the OS) builds on it.

Branch `modules` from `origin/main` (2751a14, PR #66 squash-merged; local
`main` is stale: `git fetch` first). The first commit writes this plan as
`docs/plans/modules.md`.

## What the existing code gives us (and what it doesn't)

- **Whole-program middle end.** Typecheck produces one `ThirProgram` with
  global `DefId`s and one `StructTable`; MIR, borrowck summaries
  (`borrowck/summary.rs`, fixed point over all bodies) and codegen are
  whole-program. If resolution produces *one* THIR program for all modules,
  cross-file calls, structs, methods and summaries through import cycles work
  with **no change to MIR/borrowck**. Phase 4 is mostly tests.
- **Blocker:** `summary.rs::is_public` and `docs/semantics/memory-model.md`
  say "when `pub` exists, public functions get the conservative summary". In
  3b every cross-file function is `pub`, so this would make cross-file summaries
  never narrowed (decided below: cross-package only).
- Extern dedupe is already program-wide (`items.rs::collect_functions`,
  `ConflictingExtern`), but keyed by bare name over one flat program and it
  drops the second declaration: needs module-aware labels.
- `check_program(&ast::Program, target)` is used by ~15 test files: keep it as
  a single-module wrapper (no imports, no std) so they don't change.
- No `xenon test` subcommand or `#[test]` attribute: only the docs rule is
  written. The binary is `xenonc compile|check`, not `xenon build`.
- Identifiers are ASCII `[A-Za-z_][A-Za-z0-9_]*`: a file whose stem isn't one
  can never be named by an import, so Unicode normalization can't matter.
- CI runs Linux, macOS (case-insensitive FS) and Windows: the exact-case and
  platform-file tests get real coverage.

## Data structures

```text
source.rs     SourceMap { files: IndexVec<FileId, SourceFile{path, text, base}> }
              Span stays (start,end) in one global offset space: each file gets a
              disjoint [base, base+len] range (rustc BytePos style). Lexer takes
              a base offset. SourceMap::locate(span) -> (FileId, local range).
              No churn in the 25k lines that carry Span.

frontend/ast  Module { imports: Vec<Import>, functions, structs, impls, exports }
              Import { kind: Module{path, alias} | Names{path, items: [(name, alias)]}
                       | Glob{path}, span }
              Export { name, alias, from: ModPath, span }
              Visibility on Function / StructDecl (pub span)
              TypeExprKind::Named(Path)   Path = Vec<(String, Span)>
              MethodCall gains named args (so `geo.Rect(w = 1)` parses);
              the checker rejects named args on real methods as today.

driver/loader ModuleGraph { modules: IndexVec<ModuleId, Module>, by_path:
              BTreeMap<ModPath, ModuleId>, entry: ModuleId, sources: SourceMap }
              Module { path: ModPath{package: App|Std, segments}, file: FileId,
                       ast, is_api_file, children: BTreeMap<String, ModuleId> }
              Discovery: BFS from the entry file, imports in source order.
              Never lists directories to decide what to load -> order is
              independent of the OS.

middle/resolve (new, between parse and typecheck)
              Namespace per module (its own declarations + loaded children):
                BTreeMap<String, Decl>,  Decl = Fn(DefId) | Struct(StructId)
                                               | Module(ModuleId)
              Interface per module (what `from m import x` may name):
                own-package caller: pub decls + child modules
                other-package caller: the API file's `export` lines only
              FileScope per module:
                BTreeMap<String, Binding{ decl, source: Local|Explicit(import idx)
                                          |Glob(import idxs), span }>
                + glob candidates kept separately, resolved lazily on use
                + used: BitSet<import idx>  (unused-import warning)
              `source` is recorded for step 6 trait-method priority.
```

Typecheck keeps global `DefId`/`StructId` numbering (modules in `ModuleId`
order, items in source order) but looks names up through the current
function's `FileScope` instead of `by_name`. `FnItem` gains `module: ModuleId`.
`StructDef` gains `module` for qualified display when two types share a name.

## Where each rule is enforced

| Rule | Where |
|---|---|
| one entry file; several files -> error with hint | `driver/config.rs` (clap keeps `Vec<PathBuf>` so we can print our own message; `Session.source` becomes one path) |
| `--crate-type` other than `bin`, `--crate-name` -> "not supported yet" | `driver/config.rs` |
| std location: `--std-dir`, `XENON_STD_DIR`, exe-relative (`<exe>/../lib/xenon`), build-time repo fallback `CARGO_MANIFEST_DIR/../library`; missing -> error listing all tried | `driver/loader.rs::find_std` |
| path -> file, `net.xe` beside `net/`, exact case (compare `read_dir` names byte-for-byte per component), missing module (show path tried), root clash (`std.xe`/`std/` in user root, both paths named) | `driver/loader.rs` |
| platform stopgap `std.io.platform` -> `platform_{posix,windows}.xe` (`TODO(platform-stopgap)`, std only) | one function in `loader.rs` |
| import syntax, trailing comma, "expected `,` or `;` after `X`", imports-first, module-level `let`/`var`, `export` grammar | `frontend/parser.rs` (new keywords `import from export pub` in `tokens.rs`) |
| self-import, std internal file from user code ("`std.io` is internal to std; import `print` from `std`"), missing name, non-`pub` item, clashes, module-vs-item, `*` priority/ambiguity, unused import warning, `export` only in API files and only of `pub` items | `middle/resolve` |
| `impl` in the type's module | resolve (impl target looked up in own namespace only) |
| `#[entry]` counts only in the entry module; elsewhere an ordinary fn | typecheck `GlobalCtxt::collect` |
| mangling `xe.<pkg>.<module path>.<name>`; entry module = package root | `items.rs::collect_functions` |
| program-wide extern signature check, naming both declarations (and files) | `items.rs` (keyed by C name across modules) |
| "`print` is not defined; it's in std: `from std import print;`" | resolve: undefined-name hint from std's interface |
| diagnostics in the right file/line; labels across files; warnings; JSON gains `file`, `line`, `type: warning` | `driver/diagnostics.rs` (ariadne multi-source via `SourceMap`) |

Resolution order (cycles are free because nothing depends on visiting order):
1. load + parse all reachable files (imports and `a.b.c` paths, see Decisions);
2. collect every module's declarations -> namespaces, DefIds, StructIds;
3. build each module's interface (API exports checked against pub decls);
4. resolve every file's imports against interfaces -> FileScopes;
5. resolve signatures/struct fields, then bodies (existing typecheck), looking
   names up in the FileScope; `*` ambiguity reported here, only on use.

Errors stay first-error-wins as today; modules are processed in `ModuleId`
order, so the reported error is deterministic.

## Phases (build green and one commit per phase)

1. **Source map, CLI, loader.** `SourceMap` + lexer base offset; Emitter over
   the map (multi-file ariadne, JSON `file`/`line`); single entry file and the
   hint; `--crate-type`/`--crate-name`; std discovery; module loader with exact
   case, roots, root clash, `net.xe` + `net/`. Prelude still embedded, still
   concatenated as one extra "file" in the map. Tests: CLI errors, case, clash.
2. **Parsing.** Keywords, `import` / `from … import` (aliases, multi-line,
   trailing comma, `*`), `export … [as …] from …`, `pub`, dotted type paths,
   named args on `a.B(..)`; imports-first and globals errors. Parser tests.
3. **Resolution.** `middle/resolve`, ModuleGraph -> one THIR program; per-file
   scopes, visibility, API files, clashes, module-vs-item, unused-import
   warning (+ `--warnings-as-errors`), entry only in the entry module.
   Fixture runner lands here.
4. **Cross-module typecheck/MIR/borrowck.** Paths in expressions and types,
   methods via the type, construction across files; summaries across files
   and through cycles, both borrowck modes. `is_public` = exported by std.
5. **Mangling + extern check.** Module paths in symbols; extern conflicts
   across files naming both; `nm` tests.
6. **std to files.** `library/std.xe` (`export print from std.io;`),
   `library/std/io.xe`, `library/std/io/platform_{posix,windows}.xe`
   (`TODO(platform-stopgap)`); delete `prelude*.xe`, `is_prelude`,
   `private_by_name`; add `from std import print;` to tests, examples, docs
   (doc harness hoists `import`/`from` lines and `//# from std import print;`
   setup lines above the generated entry). Roadmap: "remove the platform
   stopgap" under step 7.
7. **`*` imports** with the priority rules (local > explicit > `*`; `*` vs `*`
   different items = error on use only; same item fine; order irrelevant; no
   re-export; built from the same interface list as named imports).
8. **Red team, docs, changelog.** Copilot red team given only section 1;
   triage, fix, regression test each. Docs: `docs/language/modules-and-imports.md`
   (reference), `compiler-cli.md`, `program-entry.md`, `standard-library.md`,
   `externs-mangling-and-print.md`, memory-model (summaries vs `pub`), roadmap,
   changelog, new `docs/friction-log.md`. Editor keywords in `editors/vscode`.

## Fixture layout (multi-file tests)

`compiler/tests/modules/<case>/` with `main.xe` as entry plus any modules;
`compiler/tests/modules.rs` runs every case (sorted) with `xenonc check
--error-format json`, and `compile` + run when it expects stdout. Directives
in `main.xe` header comments:

```text
// stdout: 3                      (compile + run, compare, as today)
// error: <message> @ parser.xe:4 (first error: message, file, line)
// warning: unused import `x` @ main.xe:1
// args: --std-dir missing        (extra CLI args)
// borrowck: both                 (default: run in places and whole modes)
```

Determinism test: compile a multi-module case twice (and with the module
files' mtimes/creation order changed) and compare `.o`, `.ll` and stderr bytes.

## Delegation (Copilot)

Delegated, then reviewed by me before each commit: adding
`from std import print;` across tests/docs; writing fixture folders from case
lists I specify; moving prelude code into `library/`; doc/changelog drafts;
the red team. Kept: this plan, loader, resolver, typecheck integration,
summaries, mangling.

## Decisions (answered 2026-12-16)

- **Summaries:** only cross-package items (the items std exports) get the
  conservative summary. In-package `pub` keeps
  inferred summaries. `is_public` becomes "visible to another package";
  `memory-model.md` updated to match.
- **`import net.tcp;` binds `net`** (Python style); you write `net.tcp.X`.
  Inside the user's package, `import net;` reaches every file under `net/`
  (a path `net.a.b` loads `net/a.xe`, found by a syntactic pre-pass over
  bodies and types before collection), and `pub` decides which items are
  usable. For another package (std), the prefix reaches only what its API
  file exposes: `import std; std.io.print(1)` is an error ("`std.io` is
  internal to std; import `print` from `std`"). A local variable may not
  take the name of a module imported into its file (error), so the pre-pass
  is exact.
- **Members need `pub` too.** Fields, methods, associated functions and
  properties follow the declaration rule: nothing = the type's own file,
  `pub` = the package. Parser accepts `pub` on fields and impl members.
  Building `Rect(width = .., height = ..)` outside the type's file needs every
  field visible (otherwise use a `pub` associated constructor). Errors name the
  private member and where it's declared (label in the other file).
  Finer levels (`pub(get)`) come later. Enforced in `typecheck/structs.rs`
  (`lookup_member`, `check_construct`) by comparing the member's module with
  the current function's module.
- **Importing the entry file by name** (`from main import helper` with
  `main.xe` as entry) names the package root: same items, symbols
  `xe.app.helper`, never a second copy. Tests: that build, and a second entry
  in the same folder importing `main` where `main.xe` is an ordinary module
  (`xe.app.main.helper`), and the same `from main import helper` works in
  both builds; in neither is the module loaded twice.

## Defaults I'll take unless you say otherwise

- **An API file's public API is its `export` lines only** (decided). A `pub`
  item declared directly in `std.xe` is visible inside std, not to other
  packages; to publish it, move it into a module and export it. Reading the
  export lines shows the whole API, like a C header, and this is the
  reversible direction. `export` anywhere but an API file is "not supported
  yet".
- `from net import tcp` may name a child module; `*` brings items only.
- A `pub fn` whose signature uses a private struct is allowed in 3b (noted
  in docs as a gap to close with packages).
- Symlinks are followed; a module's identity is its import path.
- Diagnostic names of module functions are `parser.helper` (root stays bare,
  so `NEWLY_ACCEPTED` keys don't move).
- `--sysroot` and `-I` stay unused; std uses `--std-dir` as specified.

## Verification

- `cargo test --workspace --all-targets --all-features` (whole suite, both
  borrowck modes via the existing tests + new fixtures), `cargo clippy
  --workspace --all-targets --all-features -- -D warnings`, `cargo fmt
  --all -- --check`, doc-example test, `NEWLY_ACCEPTED`/`NEWLY_REJECTED`
  monotonicity unchanged.
- Manual: `cargo run -- compile compiler/tests/modules/cycle_three/main.xe
  && ./out; echo $?` prints 7, the exit code its header expects,
  `nm out.o | grep xe.` shows `xe.app.parser.helper`, `xe.std.io.print`,
  unmangled `write`.
- CI on Linux/macOS/Windows for case and platform-file tests.

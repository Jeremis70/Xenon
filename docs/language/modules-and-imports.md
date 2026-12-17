# Modules and Imports

A program is made of modules. **One file is one module, and folders group
modules.** Nothing is declared by hand: the file system is the module tree.

## Files and roots

```text
app/
├── main.xe          the entry file: the root of the package
├── parser.xe        module `parser`
├── net.xe           module `net` (optional: a folder may have its own code)
└── net/
    ├── http.xe      module `net.http`
    └── tcp.xe       module `net.tcp`
```

- `import parser` loads `parser.xe`; `import net.http` loads `net/http.xe`.
  A folder may also have code of its own in a file beside it: `net.xe` next
  to `net/`.
- There are two roots: **`std`**, the standard library, and **the user's
  package**, rooted at the folder of the entry file. An import path is always
  the folder path from one of them. There is no search path, and subfolders
  are never searched.
- A file or folder that would shadow a root (`std.xe` or `std/` in the
  user's root) is an error naming both.
- **The case of a path must match exactly**, on every platform, even on file
  systems that ignore case: `import Parser` does not load `parser.xe`.
- Imports are **absolute**: there is no `..` or `super`. Use `as` to shorten
  a long path.
- **Only files reached through imports are compiled.** The compiler starts
  from the entry file and follows its imports. Importing never runs code.

## Syntax

```sketch
import net;                              // then net.tcp.Socket
import net.tcp as tcp;                   // then tcp.Socket
from net.tcp import Socket, Listener as L;
from std import
    print,                               // a list may span lines,
    Option, Some, None,                  // and end with a comma
;
from geometry import *;
```

- Every import comes before any other declaration of its file.
- An import ends at its `;`, so a list spans lines without extra syntax. A
  forgotten `;` is reported where it is missing: ``expected `,` or `;` after
  `Option` ``.
- An import affects only its own file.
- `import net.tcp;` binds `net`: write `net.tcp.Socket`. Through that name,
  only `net.tcp` and the modules below it are reachable: `net.udp.send()`
  is an error, "`net.udp` is not imported: add `import net.udp;`", and so
  is `net.version()`, a function of `net.xe` ("add `import net;`").
  Several imports of one name combine: `import net.tcp; import net.http;`
  reaches both.
- Inside the user's package, `import net;` reaches every module under
  `net/`: `net.tcp.Socket` loads `net/tcp.xe`. A file is read only when a
  path reaches it.
- A variable cannot take the name of a module imported in its file.
- A module is not a value, so parentheses end a path: `(net).tcp.f()` is
  an error ("`net` is a module, not a value"); write `net.tcp.f()`.
- A full path cannot be written without importing it. Using a module of the
  package without its import gets a hint: "`net` is a module; add
  `import net;` at the top".
- `from` is a keyword only where an import starts, so it can still name a
  field or a variable.

## Visibility

- Without a marker, a declaration is usable **in its own file only**.
- `pub` makes it usable **from the other files of the same package**.

This applies to functions, `extern fn`s, structs, and also to struct fields
and `impl` members (methods, associated functions, properties). A type's
methods come with the type: importing `Rect` is enough to call `r.area()`,
if `area` is `pub`. Building `Rect(width = 1, height = 2)` outside the
type's file needs every field to be `pub`; otherwise, give the type a `pub`
constructor. An error names the private member and where it is declared.

```sketch
pub struct Rect {
    pub u32 width;
    pub u32 height;
}

impl Rect {
    pub fn area(&self) -> u32 { return self.width * self.height; }
    fn helper(&self) {}                  // only in this file
}
```

### API files

Other packages never see a package's internal files, whatever is `pub` in
them: they see only its **API file**, the root file of the package, and in
it only its `export` lines. Reading those lines shows the whole API, like a
C header. For `std`, the API file is `std.xe`:

```sketch
// std.xe
export print from std.io;
export write as put from std.io;          // `as` renames
export Map, Set, List from std.collections;
export
    read,
    read_line as line,                    // `as` for each name
from std.input;
```

- `from std import print;` works; `from std.io import print;` is an error:
  "`std.io` is internal to std; import `print` from `std`".
- `export Name from module;` and `export Name as Other from module;` name a
  `pub` declaration of a module of the same package. A line may list
  several names, like an import list: over several lines, with a trailing
  comma before `from`, and `as` for each name. There is no `export *`.
- The members of a struct are reached from another package only if the
  struct itself is exported: a function std exports may return a struct it
  does not, but the caller cannot use its fields or methods.
- A `pub` declaration written in the API file itself is visible inside the
  package, not to other packages: to publish it, move it into a module and
  export it.
- Only std has an API file for now. The user's package has no consumers yet,
  so its root file has no `export` lines (`export` there is "not supported
  yet"). Exporting a whole module (`export io from std.io;`) is reserved for
  later.

## Names and clashes

Every name a file uses comes from a declaration of the file or from one of
its imports. These are errors:

- two explicit imports of different items under one name (rename one with
  `as`);
- an explicit import and a declaration of the file with the same name;
- a module and a declaration with the same name in the same namespace, such
  as a file `parser.xe` and a function `parser` in the entry file;
- a file importing itself;
- a declaration, import or variable named `std`: it is the name of the
  standard library's root and always means it (`import std;` itself is
  fine).

The same item reached through two paths is not a clash. An unused import is
a warning, never an error (`--warnings-as-errors` turns it into one).

A name that std exports but the file does not import gets a hint:
"`print` is not defined; it's in std: `from std import print;`".

## `*` imports

`from m import *` imports every name that could be imported by name from
`m`, at the lowest priority:

- It brings exactly what named imports from `m` could: from another package,
  the API file's exports; from the same package, the module's `pub`
  declarations. Never private declarations, never child modules or their
  contents.
- A declaration of the file, or an explicit import, beats a `*` name
  silently.
- Two `*` imports offering *different* items under one name are an error
  only where the name is used, naming both modules. The same item through
  two `*` imports is fine. Import order never decides.
- A `*` import never re-exports: if `a.xe` does `from b import *`, another
  file cannot import from `a` a name that lives in `b`.

## Cycles

Files of the same package may import each other (`a.xe` and `b.xe` both
importing the other): every file is loaded, then every declaration
collected, and only then are imports and bodies resolved. A function may
call a function of a file that imports it back, and the borrow check's
summaries are worked out across files, through such cycles too.

Module-level `let` and `var` (globals) are not supported yet: a module holds
functions, structs, `impl` blocks and `extern fn`s. An `impl` must be in the
module that declares its type.

## The entry file

The compiler takes **one entry file**, the one holding the `#[entry]`
function. It is the package root: its declarations' symbols are
`xe.app.<name>`. Another file may import it by its file name
(`from main import helper` when the entry is `main.xe`); that names the root
module, never a second copy.

An `#[entry]` function in an imported file is an ordinary function, so any
file with one can be built as its own program; in that build, `main.xe` is
an ordinary module (`xe.app.main.helper`).

Not supported yet: entry files in subfolders that import from the main code
(the package root would move), and a default entry file.

## Testing (planned)

There is no `test` command yet. When it comes, it will compile every `.xe`
file under the package root, so that a test in a file nothing imports still
runs, while a build follows imports only.

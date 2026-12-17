# Standard Library

The standard library, `std`, is ordinary Xenon source, read by the compiler
like the user's own modules. It lives in the repository's `library/`
folder; see [Compiler CLI](../tooling/compiler-cli.md#finding-std) for how
the compiler finds it.

```text
library/
├── std.xe                 the API file: what other packages see
└── std/
    ├── io.xe              module `std.io`: print
    └── io/
        ├── platform_posix.xe
        └── platform_windows.xe
```

## Using it

Nothing from std is in scope by default, not even `print`: import what a
file uses.

```xe
from std import print;

#[entry] fn main() {
    print(42);
}
```

`from std import *;` imports everything std exports. A name std exports but
the file did not import gets a hint: "`print` is not defined; it's in std:
`from std import print;`".

## The API file

`std.xe` holds only `export` lines; they are the whole public API of std.
A line may list several names (`export Map, Set from std.collections;`):

```sketch
export print from std.io;
```

Other packages see a name of std only if `std.xe` exports it. The modules
behind it are internal: `from std.io import print` is an error, "`std.io` is
internal to std; import `print` from `std`". Inside std, files use each
other with `pub` like any package. A function std exports is borrow-checked
by callers from its signature alone, so changing its body never breaks
them.

## Contents

| Name | Module | Description |
|---|---|---|
| `print(i128 value)` | `std.io` | Writes `value` in decimal and a newline to standard output. See [`print`](../reference/externs-mangling-and-print.md#print). |

## Platform files

`std.io.platform` is a stopgap: the module loader reads it from
`platform_posix.xe` or `platform_windows.xe`, depending on the host, until
`#[cfg]` or comptime can choose per target (roadmap, step 7). Only std may
use this; both files are type-checked on every host by the test suite.

## Planned

Collections, strings, files and the rest of the OS interface come with the
later roadmap steps.

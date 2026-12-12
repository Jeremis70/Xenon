# Traits

This page summarizes special trait-like protocols currently described in the draft documentation.

## Iterable

`Iterable` allows use in `for (each x in obj)` loops.

```xe planned
impl Iterable for u32 -> u1 {    // planned: traits
    yield (x >> 0) & 1
    yield (x >> 1) & 1
}
```

## Indexable

`Indexable_get` and `Indexable_set` provide `obj[index]` read/write behavior.

```xe planned
impl Indexable_get for u32 -> u1 {    // planned: traits
    x[i] => (x >> i) & 1
}

impl Indexable_set for u32 {    // planned: traits
    x[i] = value => x = (x & ~(1 << i)) | ((value & 1) << i)
}
```

## Callable

`Callable` allows custom function-like objects.

```xe planned
struct Closure { i32 captured; }
impl Callable for Closure {    // planned: traits
    call(args) => { ... }
}
```

## Rangeable

`Rangeable` is described as controlling range-expression behavior.

## Uncertain

- Syntax for these trait forms is explicitly marked as not final.
- Exact trait declaration grammar and method signatures are TBD.

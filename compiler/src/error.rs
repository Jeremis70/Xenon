use crate::middle::mir::interpret::KnownTrap;
use crate::source::Span;
use crate::types::Type;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct LexError {
    pub message: String,
    pub span: Span,
}

impl LexError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }
}

pub type LexResult<T> = Result<T, LexError>;

#[derive(Debug, thiserror::Error)]
#[error("{message} (span {}..{})", span.start, span.end)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

impl ParseError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }
}

pub type ParseResult<T> = Result<T, ParseError>;

#[derive(Debug, thiserror::Error)]
pub enum TypeError {
    #[error("unknown type: `{0}`")]
    Unknown(String),
    #[error(
        "`{ty}` is too wide: an integer type has at most {} bits",
        crate::types::MAX_INT_WIDTH
    )]
    IntegerTooWide { ty: String },
}
#[derive(Debug, thiserror::Error)]
pub enum SemanticError {
    #[error("array literal expects {expected} element(s), found {found}")]
    ArrayLengthMismatch {
        expected: u32,
        found: usize,
        span: Span,
    },
    #[error("the number of elements must be a constant")]
    ElementCountNotConstant { span: Span },
    /// An operation of a constant traps, as [`check_known_panics`] reports
    /// of any other.
    ///
    /// [`check_known_panics`]: crate::middle::mir::analysis::check_known_panics
    #[error("{trap}")]
    ConstantTraps { trap: Box<KnownTrap>, span: Span },
    #[error(
        "the length of a slice is not known at compile time: build the array from a `[N]T` \
         array, or from a range with constant bounds"
    )]
    ElementsOfSlice { span: Span },
    #[error(
        "`{clause}` is not allowed in an array: the number of elements must be known at \
         compile time"
    )]
    ArrayClause { clause: &'static str, span: Span },
    #[error("empty array literal requires an array type")]
    EmptyArrayWithoutType { span: Span },
    #[error("cannot index non-array type `{ty}`")]
    IndexOfNonArray { ty: Type, span: Span },
    #[error("array index must be an integer, found `{ty}`")]
    InvalidArrayIndex { ty: Type, span: Span },
    #[error(
        "a bound inside `[]` is from 0 to the length, not {bound}: to run down to the first element, write `to 0`, as in `last to 0`"
    )]
    NegativeUntil {
        bound: num_bigint::BigInt,
        span: Span,
    },
    /// `what` is what has the type `ty`: an index, a step or a conversion.
    #[error(
        "cannot check a `{ty}` {what} here: it takes an integer wider than {} bits",
        crate::types::MAX_INT_WIDTH
    )]
    CheckTooWide {
        what: &'static str,
        ty: Type,
        span: Span,
    },
    #[error("array index {index} is out of bounds for length {len}")]
    ArrayIndexOutOfBounds {
        index: num_bigint::BigInt,
        len: u32,
        span: Span,
    },
    #[error("multiple indices are only allowed as the target of a plain assignment")]
    MultiIndexAsValue { span: Span },
    #[error("constant {value} is out of range for type `{ty}` in binding `{name}` (span {}..{})", span.start, span.end)]
    ConstantOutOfRange {
        name: String,
        value: num_bigint::BigInt,
        ty: Type,
        span: Span,
    },
    #[error("type mismatch: expected `{expected}`, found `{found}`")]
    TypeMismatch {
        expected: String,
        found: String,
        span: Span,
    },
    #[error("condition must be `bool`, found `{found}`")]
    ConditionNotBool { found: String, span: Span },
    #[error("return type mismatch: expected `{expected}`, found `{found}`")]
    ReturnTypeMismatch {
        expected: String,
        found: String,
        span: Span,
    },
    #[error("invalid operands for `{op}`: {detail}")]
    InvalidOperands {
        op: String,
        detail: String,
        span: Span,
    },
    #[error("cannot cast `{from}` to `{to}`{}", note.map(|n| format!(": {n}")).unwrap_or_default())]
    InvalidCast {
        from: Type,
        to: Type,
        note: Option<&'static str>,
        span: Span,
    },
    #[error(
        "`{from} as {to}` may not fit: use `{to}.checked(x)` to trap if it doesn't, or \
             {truncate} to keep the low {width} bits"
    )]
    NarrowingCast {
        from: Type,
        to: Type,
        /// The call that keeps the low bits.
        truncate: String,
        width: u32,
        span: Span,
    },
    #[error("`{to}.truncate` would widen `{from}`: {instead}")]
    WideningTruncate {
        from: Type,
        to: Type,
        /// What to write instead.
        instead: String,
        span: Span,
    },
    #[error("`{to}.{function}` converts integers, found `{found}`")]
    IntegerConversion {
        to: Type,
        function: &'static str,
        found: Type,
        span: Span,
    },
    #[error("`{ty}` has no function `{name}`{}", if *has_any {
        ": it has `checked` and `truncate`"
    } else {
        ": only integer types have functions, `checked` and `truncate`"
    })]
    UnknownTypeFunction {
        ty: Type,
        name: String,
        /// Whether the type has functions at all.
        has_any: bool,
        span: Span,
    },
    #[error("{message}")]
    InvalidTypeName { message: String, span: Span },
    #[error("undefined variable `{name}`")]
    UndefinedVariable { name: String, span: Span },
    #[error("undefined function `{name}`")]
    UndefinedFunction { name: String, span: Span },
    #[error("function `{name}` expects {expected} argument(s), got {got}")]
    ArgumentCountMismatch {
        name: String,
        expected: usize,
        got: usize,
        span: Span,
    },
    #[error(
        "argument type mismatch for `{name}` parameter {index}: expected `{expected}`, found `{found}`"
    )]
    ArgumentTypeMismatch {
        name: String,
        index: usize,
        expected: String,
        found: String,
        span: Span,
    },
    #[error("`break` outside of a loop")]
    BreakOutsideLoop { span: Span },
    #[error("`continue` outside of a loop")]
    ContinueOutsideLoop { span: Span },
    #[error("loops don't produce values; assign a variable or return from a helper function")]
    LoopValue { span: Span },
    #[error("no enclosing loop is labeled `{name}`")]
    UnknownLabel { name: String, span: Span },
    #[error("an enclosing loop is already labeled `{name}`; give this loop another label")]
    DuplicateLabel { name: String, span: Span },
    #[error("`repeat` count must be an integer, found `{ty}`")]
    NonIntegerRepeatCount { ty: Type, span: Span },
    #[error("an array has at most 4294967295 elements, this one {count}")]
    ArrayTooLong {
        count: num_bigint::BigInt,
        span: Span,
    },
    #[error("`{ty}` is too large: its size in bytes does not fit in `isize`")]
    TypeTooLarge { ty: Type, span: Span },
    #[error("`repeat` count cannot be negative")]
    NegativeRepeatCount { span: Span },
    #[error("cannot tell the type of this range; write it: `for i32 i in ..`")]
    RangeTypeUnknown { span: Span },
    #[error("range bounds must be integers, found `{ty}`")]
    NonIntegerRange { ty: Type, span: Span },
    #[error("range step cannot be zero")]
    ZeroRangeStep { span: Span },
    #[error("cannot loop over a value of type `{ty}`")]
    NotIterable { ty: Type, span: Span },
    #[error("loop variable is `{found}` but the elements are `{expected}`")]
    LoopVariableType {
        expected: Type,
        found: Type,
        span: Span,
    },
    #[error("a `with` counter must be an integer, found `{ty}`")]
    NonIntegerCounter { ty: Type, span: Span },
    #[error("no `#[entry]` function found")]
    NoEntryPoint,
    #[error("multiple `#[entry]` functions: a program has one entry point")]
    MultipleEntryPoints { first_span: Span, span: Span },
    #[error("entry function must take no parameters")]
    EntryWithParams { span: Span },
    #[error(
        "entry function must return `u8` or `()`, found `{found}`: exit codes are 8 bits on POSIX systems"
    )]
    EntryWrongReturn { found: Type, span: Span },
    #[error("unknown attribute `{name}`")]
    UnknownAttribute { name: String, span: Span },
    #[error("invalid assignment target: expected an addressable location")]
    NotAPlaceExpression { span: Span },
    #[error("cannot dereference `{found}`: expected a pointer type")]
    CannotDereference { found: String, span: Span },
    #[error("{what} is a reference and dereferences automatically; remove the `*`")]
    DerefOfReference { what: String, span: Span },
    #[error("address literal requires a pointer or reference type in context")]
    AddressLiteralWithoutPointerType { span: Span },
    #[error(
        "an address literal cannot be a `{ty}`: an address alone has no length{}",
        if *ty == Type::str() {
            " and is not checked text; write a string literal"
        } else {
            "; make the view with `@` from an array"
        }
    )]
    AddressLiteralAsView { ty: Type, span: Span },
    #[error(
        "cannot tell what `@` makes here: give its destination a type, such as `&T`, `&mut T`, `*T` or `*mut T`"
    )]
    AddressOfWithoutType { span: Span },
    #[error("{}", access.message(root))]
    NotWritable {
        root: WriteRoot,
        access: WriteAccess,
        span: Span,
    },
    #[error("literal {value} is out of range for type `{ty}`")]
    LiteralOutOfRange {
        value: num_bigint::BigInt,
        ty: Type,
        span: Span,
    },
    #[error("unknown type `{name}`")]
    UnknownType { name: String, span: Span },
    #[error("struct `{name}` is defined more than once")]
    DuplicateStruct {
        name: String,
        first_span: Span,
        span: Span,
    },
    #[error("`{name}` is defined as both a struct and a function")]
    NameConflict {
        name: String,
        first_span: Span,
        span: Span,
    },
    #[error("`{name}` is a built-in type and cannot name a struct")]
    BuiltinTypeName { name: String, span: Span },
    #[error("struct `{ty}` has more than one member named `{name}`")]
    DuplicateMember {
        name: String,
        ty: String,
        first_span: Span,
        span: Span,
    },
    #[error(
        "struct `{name}` contains itself; use a pointer `*{name}` to refer to another `{name}`"
    )]
    RecursiveStruct { name: String, span: Span },
    #[error(
        "a range of elements has no member `{name}`; refer to it with `@` as a slice first, as \
         `let {slice} s = @a[0 to last];`, and use `s.{name}`"
    )]
    RangeMember {
        name: String,
        slice: String,
        span: Span,
    },
    #[error("`{found}` has no member `{name}`")]
    NoSuchMember {
        name: String,
        found: String,
        span: Span,
    },
    #[error("missing field `{name}` in `{ty}(..)`")]
    MissingField {
        name: String,
        ty: String,
        span: Span,
    },
    #[error("struct `{ty}` has no field `{name}`")]
    UnknownField {
        name: String,
        ty: String,
        span: Span,
    },
    #[error("field `{name}` is given more than once")]
    DuplicateFieldInit {
        name: String,
        first_span: Span,
        span: Span,
    },
    #[error("`{ty}` is a struct: name its fields, as in `{ty}(field = value)`")]
    PositionalStructArgs { ty: String, span: Span },
    #[error("`{name}` is a function: its arguments cannot be named")]
    NamedArgsOnFunction { name: String, span: Span },
    #[error("cannot add an `impl` to `{name}`: no struct has that name")]
    UnknownImplTarget { name: String, span: Span },
    #[error("`self` is only available in a method")]
    SelfOutsideMethod { span: Span },
    #[error("`{name}` is used on a value of type `{ty}`, not on `{ty}` itself")]
    MethodNeedsReceiver {
        name: String,
        ty: String,
        span: Span,
    },
    #[error("`{name}` is not a method of `{ty}`")]
    NotAMethod {
        name: String,
        ty: String,
        span: Span,
    },
    #[error("`{name}` is a function of `{ty}`: call it, as in `.{name}(..)`")]
    MethodNotCalled {
        name: String,
        ty: String,
        span: Span,
    },
    #[error(
        "`{name}` is a computed property of `{ty}`: it cannot be assigned or have its address taken"
    )]
    PropertyNotAssignable {
        name: String,
        ty: String,
        span: Span,
    },
    #[error("`{name}` is a property of `{ty}`: read it without parentheses, as `.{name}`")]
    PropertyCalled {
        name: String,
        ty: String,
        span: Span,
    },
    #[error(
        "no function `{name}` takes ({arguments}); {}",
        list_candidates(candidates)
    )]
    NoMatchingOverload {
        name: String,
        /// The arguments seen, as `` `i32` `` or `an integer literal`.
        arguments: String,
        /// Every function of the set, written `f(T1, T2)`, with its span.
        candidates: Vec<(String, Span)>,
        span: Span,
    },
    #[error(
        "the call of `{name}` is ambiguous: {} {} these arguments; {hint}",
        join_candidates(candidates),
        if candidates.len() == 2 { "both take" } else { "all take" }
    )]
    AmbiguousCall {
        name: String,
        /// The functions that remain, written `f(T1, T2)`, with their spans.
        candidates: Vec<(String, Span)>,
        /// How to pick one.
        hint: String,
        span: Span,
    },
    #[error(
        "function `{name}` is defined more than once with the parameter types ({params}); \
         functions of one name need different parameter types"
    )]
    DuplicateOverload {
        name: String,
        params: String,
        first_span: Span,
        span: Span,
    },
    /// Arguments of `never`'s parameter types all fit `other` too. The two
    /// are refused together even though an argument typed by its context,
    /// such as `@x`, could tell them apart.
    #[error(
        "`{never}` cannot be declared beside `{other}`: arguments of its parameter types also \
         fit the other; give the two functions different names"
    )]
    OverloadNeverChosen {
        never: String,
        other: String,
        first_span: Span,
        span: Span,
    },
    #[error("function `{name}` is defined more than once")]
    DuplicateFunction {
        name: String,
        first_span: Span,
        span: Span,
    },
    #[error(
        "extern function `{name}` has conflicting declarations: `{first_signature}` and `{signature}`; \
         every declaration of one C symbol needs the same signature"
    )]
    ConflictingExtern {
        name: String,
        first_signature: String,
        signature: String,
        first_span: Span,
        span: Span,
    },
    #[error("two functions get the symbol `{symbol}`; rename one")]
    SymbolClash {
        symbol: String,
        first_span: Span,
        span: Span,
    },
    #[error("extern symbol `main` conflicts with the generated entry point")]
    ExternEntrySymbolConflict { span: Span },
    #[error("`{name}` is both {what} and the module `{module}`: rename one")]
    ModuleItemClash {
        name: String,
        what: &'static str,
        module: String,
        span: Span,
    },
    #[error(
        "`{first}` and `{second}` are both the module `{name}` of the entry file, \
         which is also the module `{alias}`; rename one"
    )]
    ModuleClash {
        name: String,
        first: String,
        second: String,
        alias: String,
        span: Option<Span>,
    },
    #[error("`export` lines are only allowed in std's API file `std.xe` for now")]
    ExportOutsideApiFile { span: Span },
    #[error("an API file exports only from its own package, not from `{module}`")]
    ExportFromOtherPackage { module: String, span: Span },
    #[error("`{module}` has no `{name}`")]
    NoSuchItem {
        module: String,
        name: String,
        span: Span,
    },
    #[error("`{name}` is a module: exporting a module is not supported yet")]
    ExportOfModule { name: String, span: Span },
    #[error("`{name}` must be `pub` in `{module}` to be exported")]
    ExportNotPub {
        name: String,
        module: String,
        decl_span: Span,
        span: Span,
    },
    #[error("`{name}` is exported twice, as different items")]
    DuplicateExport { name: String, span: Span },
    #[error("`{package}` exports no `{name}`")]
    NotExported {
        package: String,
        name: String,
        span: Span,
    },
    #[error("`{name}` is private to `{module}`: mark it `pub` to use it from another file")]
    PrivateItem {
        name: String,
        what: &'static str,
        module: String,
        decl_span: Span,
        span: Span,
    },
    #[error("`{module}` is internal to {package}; {}", match item {
        Some(item) => format!("import `{item}` from `{package}`"),
        None => format!("import what you need from `{package}`"),
    })]
    InternalModule {
        module: String,
        package: String,
        item: Option<String>,
        span: Span,
    },
    #[error("`{path}` is not imported: add `import {import};`")]
    NotImported {
        path: String,
        import: String,
        span: Span,
    },
    #[error(
        "`{name}` is the root of the standard library, so nothing else can take its name; choose another"
    )]
    RootName { name: String, span: Span },
    #[error("`{name}` is a module; add `import {name};` at the top")]
    ModuleNotImported { name: String, span: Span },
    #[error("{message}")]
    ModuleCase { message: String, span: Span },
    #[error("a file cannot import itself (`{module}`)")]
    SelfImport { module: String, span: Span },
    #[error("`{name}` is both imported and declared in this file; rename the import with `as`")]
    ImportShadowsDeclaration {
        name: String,
        first_span: Span,
        span: Span,
    },
    #[error("`{name}` is imported twice, as different items; rename one with `as`")]
    ImportClash {
        name: String,
        first_span: Span,
        span: Span,
    },
    #[error(
        "`{name}` is ambiguous: both `{first}.*` and `{second}.*` bring it; \
         import it by name from one of them (to use both, import them by name and rename one with `as`)"
    )]
    AmbiguousGlob {
        name: String,
        first: String,
        second: String,
        span: Span,
    },
    #[error("`{name}` is not defined; it's in std: `from std import {name};`")]
    NotDefinedInStd { name: String, span: Span },
    #[error("`{name}` is a module, not {what}")]
    ModuleNotValue {
        name: String,
        what: &'static str,
        span: Span,
    },
    #[error("`{name}` is {what}, not a value")]
    NotAValue {
        name: String,
        what: &'static str,
        span: Span,
    },
    #[error("`{name}` is a member of `{ty}`, which {package} does not export")]
    StructNotExported {
        name: String,
        ty: String,
        package: String,
        span: Span,
    },
    #[error(
        "`check_program` checks one file without imports; load the program with \
         `load_program` and check it with `check_modules`"
    )]
    ImportsInSingleFile { span: Span },
    #[error("named arguments are only allowed when building a struct")]
    NamedArgsOnMethod { span: Span },
    #[error("`{name}` is {what}, not a type")]
    NotAType {
        name: String,
        what: &'static str,
        span: Span,
    },
    #[error("`{name}` names a module imported in this file; choose another name for the variable")]
    VariableShadowsModule {
        name: String,
        first_span: Span,
        span: Span,
    },
    #[error("an `impl` of `{name}` must be in the module that declares `{name}`")]
    ImplOutsideModule { name: String, span: Span },
    #[error("`{name}` is private to the file of `{ty}`: mark it `pub` to use it from another file")]
    PrivateMember {
        name: String,
        ty: String,
        decl_span: Span,
        span: Span,
    },

    #[error("type `{ty}` is not supported in an extern function: {hint}")]
    InvalidExternType { ty: Type, hint: String, span: Span },
    #[error("expected {expected} value(s), found {found}")]
    TupleArityMismatch {
        expected: usize,
        found: usize,
        span: Span,
    },
    #[error("tuple `{ty}` has no element {index}")]
    TupleIndexOutOfRange { index: u32, ty: Type, span: Span },
    #[error("`.{index}` needs a tuple, found `{found}`")]
    NotATuple {
        index: u32,
        found: String,
        span: Span,
    },
    #[error(
        "a bare `return;` needs named results or a `()` return type; this function returns `{ty}`"
    )]
    BareReturnWithoutNamedResults { ty: Type, span: Span },
    #[error("bare `return` would return the named result `{name}`, which is shadowed here")]
    ShadowedNamedResult {
        name: String,
        shadow_span: Span,
        span: Span,
    },
    #[error("`{target}` is assigned more than once in this assignment")]
    DuplicateAssignTarget { target: String, span: Span },
    #[error("`{name}` is bound more than once in this pattern")]
    DuplicatePatternBinding { name: String, span: Span },
    #[error("`_` can only be assigned to, not read")]
    WildcardAsValue { span: Span },
    #[error("`last` is only valid inside `[]` of something with a length")]
    LastOutsideBrackets { span: Span },
    #[error("`last` has no value here: `{ty}` is empty")]
    LastOfEmpty { ty: Type, span: Span },
    #[error("a slice is contiguous and ascending; loop over the range or copy it")]
    SliceNotAscending { span: Span },
    #[error("this literal has {found} bytes, but `[{expected}]u8` holds {expected}")]
    StringLengthMismatch {
        expected: u32,
        found: usize,
        span: Span,
    },
    #[error("a string literal is read-only static data; copy it into a `var [N]u8` to change it")]
    StringLiteralNotMutable { span: Span },
    #[error(
        "a `str` must be valid UTF-8, and this literal is not (byte `\\x{byte:02X}`); \
         give it the type `[]u8` to hold bytes; as an argument, pass a variable such as \
         `let []u8 b = \"...\";`"
    )]
    StringNotUtf8 { byte: u8, span: Span },
    #[error(
        "a `str` cannot be indexed: a byte may be part of a character; read its bytes with \
         `.bytes()[i]`"
    )]
    StrIndex { span: Span },
    #[error("a `str` is not a sequence of bytes; loop over its `.bytes()`")]
    StrNotIterable { span: Span },
    #[error("a range of a `str` is text to refer to: take it with `@`, as in `@s[0 until 2]`")]
    TextRangeAsValue { span: Span },
    #[error(
        "a range of elements is not a value: copy it into another range \
         (`b[0 to last] = a[1 to 3]`), compare it, loop over it, or refer to it with `@`"
    )]
    RangeAsValue { span: Span },
    #[error(
        "a range that runs down or by a step has no indices of its own; index what it is a \
         range of"
    )]
    WalkIndexed { span: Span },
    #[error(
        "a `&mut` loop over a temporary array would lose the change; store it in a `var` first"
    )]
    MutLoopOverTemporary { span: Span },
    #[error("`{ty}` has no elements to copy, compare or walk one by one")]
    NotASequence { ty: Type, span: Span },
    #[error(
        "the bytes of a `str` are not taken one by one, which could cut its characters; use \
         `.bytes()`"
    )]
    RangePlaceOfStr { span: Span },
    #[error("the range assigned to has {target} elements, but the value has {value}")]
    RangeLengthMismatch {
        target: num_bigint::BigInt,
        value: num_bigint::BigInt,
        span: Span,
    },
    #[error(
        "these ranges may share elements, and copying them would need a buffer; ranges of \
         one array are copied over each other only both up or both down one by one"
    )]
    RangesMayOverlap { span: Span },
    #[error(
        "this range runs {}, but its step is {}: write `by {}{step}`",
        if *descending { "down" } else { "up" },
        if *descending { "positive" } else { "negative" },
        if *descending { "-" } else { "" }
    )]
    RangeStepDirection {
        step: num_bigint::BigInt,
        /// Which way the bounds run.
        descending: bool,
        span: Span,
    },
    #[error(
        "these bounds don't show which way the range runs: write `by -1` after them to run down, or `by 1` to run up"
    )]
    RangeNeedsStep { span: Span },
    #[error("{what} is not supported yet")]
    NotSupportedYet { what: &'static str, span: Span },
}

pub type SemanticResult<T> = Result<T, SemanticError>;

/// Why a place cannot be changed: what [`SemanticError::NotWritable`]
/// blames.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteRoot {
    /// A variable declared with `let`.
    Let { name: String },
    /// A parameter, `self` included.
    Param { name: String },
    /// The variable of a `for` loop or one of its `with` counters.
    LoopVariable { name: String },
    /// The variable of a `for` loop over an array, which holds a copy of
    /// each element, of type `elem`.
    ElementCopy { name: String, elem: Type },
    /// The place is reached through the read-only reference or pointer
    /// `what`, of type `ty`.
    ReadOnly { what: String, ty: Type },
    /// `place` is reached through the `self` of a `&self` method.
    SelfReference { place: String, method: String },
    /// A temporary value, which nothing refers to after the change.
    Temporary,
}

/// How a place was going to be changed, for [`SemanticError::NotWritable`].
#[derive(Debug, Clone, PartialEq)]
pub enum WriteAccess {
    /// Assigned, compound-assigned, incremented, or decremented.
    Assign,
    /// Given to a `&mut T` or `*mut T` with `@`.
    Borrow,
    /// The receiver of `method`, which takes `&mut self`.
    MutSelf { method: String },
}

impl WriteAccess {
    /// The message, with its fix, for changing `root` this way.
    pub fn message(&self, root: &WriteRoot) -> String {
        let made_mut = |ty: &Type| match ty {
            Type::Reference(..) if let Some((elem, _)) = ty.as_slice() => format!("[]mut {elem}"),
            Type::Reference(inner, _) => format!("&mut {inner}"),
            Type::Pointer(inner, _) => format!("*mut {inner}"),
            other => other.to_string(),
        };
        match (self, root) {
            (WriteAccess::Assign, WriteRoot::Let { name }) => {
                format!("`{name}` is `let`; declare it with `var` to change it")
            }
            (WriteAccess::Assign, WriteRoot::Param { name }) => {
                format!("`{name}` is a parameter; copy it into a `var` to change it")
            }
            (WriteAccess::Assign, WriteRoot::LoopVariable { name }) => {
                format!("cannot assign to loop variable `{name}`")
            }
            (_, WriteRoot::ElementCopy { name, elem }) => format!(
                "`{name}` is a copy of the element; to change the elements, \
                 loop with `&mut {elem} {name}`"
            ),
            (WriteAccess::Assign, WriteRoot::ReadOnly { what, ty }) => format!(
                "cannot write through `{ty}`: {what} is read-only; make it `{}`",
                made_mut(ty)
            ),
            (WriteAccess::Assign, WriteRoot::SelfReference { place, method }) => format!(
                "cannot write `{place}`: `{method}` takes `&self`; take `&mut self` to change it"
            ),
            (WriteAccess::Borrow, WriteRoot::Let { name }) => {
                format!("`{name}` is `let`; declare it with `var` to change it through a reference")
            }
            (WriteAccess::Borrow, WriteRoot::Param { name }) => format!(
                "`{name}` is a parameter; copy it into a `var` to change it through a reference"
            ),
            (WriteAccess::Borrow, WriteRoot::LoopVariable { name }) => {
                format!("loop variable `{name}` cannot be changed through a reference")
            }
            (WriteAccess::Borrow, WriteRoot::ReadOnly { what, ty }) => format!(
                "cannot take a mutable address through `{ty}`: {what} is read-only; make it `{}`",
                made_mut(ty)
            ),
            (WriteAccess::Borrow, WriteRoot::SelfReference { place, method }) => format!(
                "cannot take a mutable address of `{place}`: `{method}` takes `&self`; \
                 take `&mut self` to change it"
            ),
            (WriteAccess::MutSelf { method }, WriteRoot::Let { name }) => format!(
                "`{method}` takes `&mut self`, but `{name}` is `let`; declare it with `var`"
            ),
            (WriteAccess::MutSelf { method }, WriteRoot::Param { name }) => format!(
                "`{method}` takes `&mut self`, but `{name}` is a parameter; copy it into a `var`"
            ),
            (WriteAccess::MutSelf { method }, WriteRoot::LoopVariable { name }) => format!(
                "`{method}` takes `&mut self`, but `{name}` is a loop variable; copy it into a `var`"
            ),
            (WriteAccess::MutSelf { method }, WriteRoot::ReadOnly { what, ty }) => format!(
                "`{method}` takes `&mut self`, but {what} is a read-only `{ty}`; make it `{}`",
                made_mut(ty)
            ),
            (WriteAccess::MutSelf { method }, WriteRoot::SelfReference { method: outer, .. }) => {
                format!(
                    "`{method}` takes `&mut self`, but `{outer}` takes `&self`; \
                     take `&mut self` to change it"
                )
            }
            (WriteAccess::MutSelf { method }, WriteRoot::Temporary) => format!(
                "`{method}` takes `&mut self`; calling it on a temporary would lose the change"
            ),
            (_, WriteRoot::Temporary) => "a temporary value cannot be changed".to_owned(),
        }
    }
}

impl SemanticError {
    pub fn span(&self) -> Option<Span> {
        match self {
            SemanticError::ConstantOutOfRange { span, .. }
            | SemanticError::ArrayLengthMismatch { span, .. }
            | SemanticError::ElementCountNotConstant { span }
            | SemanticError::ConstantTraps { span, .. }
            | SemanticError::ElementsOfSlice { span }
            | SemanticError::ArrayClause { span, .. }
            | SemanticError::EmptyArrayWithoutType { span }
            | SemanticError::IndexOfNonArray { span, .. }
            | SemanticError::InvalidArrayIndex { span, .. }
            | SemanticError::CheckTooWide { span, .. }
            | SemanticError::NegativeUntil { span, .. }
            | SemanticError::ArrayIndexOutOfBounds { span, .. }
            | SemanticError::MultiIndexAsValue { span }
            | SemanticError::TupleArityMismatch { span, .. }
            | SemanticError::TupleIndexOutOfRange { span, .. }
            | SemanticError::NotATuple { span, .. }
            | SemanticError::BareReturnWithoutNamedResults { span, .. }
            | SemanticError::ShadowedNamedResult { span, .. }
            | SemanticError::DuplicateAssignTarget { span, .. }
            | SemanticError::DuplicatePatternBinding { span, .. }
            | SemanticError::WildcardAsValue { span }
            | SemanticError::LastOutsideBrackets { span }
            | SemanticError::LastOfEmpty { span, .. }
            | SemanticError::NotSupportedYet { span, .. }
            | SemanticError::SliceNotAscending { span }
            | SemanticError::StringLengthMismatch { span, .. }
            | SemanticError::StringLiteralNotMutable { span }
            | SemanticError::StringNotUtf8 { span, .. }
            | SemanticError::StrIndex { span }
            | SemanticError::StrNotIterable { span }
            | SemanticError::TextRangeAsValue { span }
            | SemanticError::NotASequence { span, .. }
            | SemanticError::RangeAsValue { span }
            | SemanticError::MutLoopOverTemporary { span }
            | SemanticError::RangeMember { span, .. }
            | SemanticError::WalkIndexed { span }
            | SemanticError::RangePlaceOfStr { span }
            | SemanticError::RangeLengthMismatch { span, .. }
            | SemanticError::RangesMayOverlap { span }
            | SemanticError::RangeStepDirection { span, .. }
            | SemanticError::RangeNeedsStep { span }
            | SemanticError::TypeMismatch { span, .. }
            | SemanticError::ConditionNotBool { span, .. }
            | SemanticError::ReturnTypeMismatch { span, .. }
            | SemanticError::InvalidOperands { span, .. }
            | SemanticError::InvalidCast { span, .. }
            | SemanticError::NarrowingCast { span, .. }
            | SemanticError::WideningTruncate { span, .. }
            | SemanticError::IntegerConversion { span, .. }
            | SemanticError::UnknownTypeFunction { span, .. }
            | SemanticError::InvalidTypeName { span, .. }
            | SemanticError::UndefinedVariable { span, .. }
            | SemanticError::UndefinedFunction { span, .. }
            | SemanticError::ArgumentCountMismatch { span, .. }
            | SemanticError::NoMatchingOverload { span, .. }
            | SemanticError::AmbiguousCall { span, .. }
            | SemanticError::ArgumentTypeMismatch { span, .. }
            | SemanticError::BreakOutsideLoop { span }
            | SemanticError::ContinueOutsideLoop { span }
            | SemanticError::LoopValue { span }
            | SemanticError::UnknownLabel { span, .. }
            | SemanticError::DuplicateLabel { span, .. }
            | SemanticError::NonIntegerRepeatCount { span, .. }
            | SemanticError::NegativeRepeatCount { span }
            | SemanticError::ArrayTooLong { span, .. }
            | SemanticError::TypeTooLarge { span, .. }
            | SemanticError::RangeTypeUnknown { span }
            | SemanticError::NonIntegerRange { span, .. }
            | SemanticError::ZeroRangeStep { span }
            | SemanticError::NonIntegerCounter { span, .. }
            | SemanticError::NotIterable { span, .. }
            | SemanticError::LoopVariableType { span, .. }
            | SemanticError::MultipleEntryPoints { span, .. }
            | SemanticError::EntryWithParams { span }
            | SemanticError::EntryWrongReturn { span, .. }
            | SemanticError::UnknownAttribute { span, .. }
            | SemanticError::NotAPlaceExpression { span }
            | SemanticError::CannotDereference { span, .. }
            | SemanticError::DerefOfReference { span, .. }
            | SemanticError::AddressLiteralWithoutPointerType { span }
            | SemanticError::AddressLiteralAsView { span, .. }
            | SemanticError::AddressOfWithoutType { span }
            | SemanticError::NotWritable { span, .. }
            | SemanticError::LiteralOutOfRange { span, .. }
            | SemanticError::UnknownType { span, .. }
            | SemanticError::DuplicateStruct { span, .. }
            | SemanticError::NameConflict { span, .. }
            | SemanticError::BuiltinTypeName { span, .. }
            | SemanticError::DuplicateMember { span, .. }
            | SemanticError::RecursiveStruct { span, .. }
            | SemanticError::NoSuchMember { span, .. }
            | SemanticError::MissingField { span, .. }
            | SemanticError::UnknownField { span, .. }
            | SemanticError::DuplicateFieldInit { span, .. }
            | SemanticError::PositionalStructArgs { span, .. }
            | SemanticError::NamedArgsOnFunction { span, .. }
            | SemanticError::UnknownImplTarget { span, .. }
            | SemanticError::SelfOutsideMethod { span }
            | SemanticError::MethodNeedsReceiver { span, .. }
            | SemanticError::NotAMethod { span, .. }
            | SemanticError::MethodNotCalled { span, .. }
            | SemanticError::PropertyNotAssignable { span, .. }
            | SemanticError::PropertyCalled { span, .. }
            | SemanticError::DuplicateFunction { span, .. }
            | SemanticError::DuplicateOverload { span, .. }
            | SemanticError::OverloadNeverChosen { span, .. }
            | SemanticError::ConflictingExtern { span, .. }
            | SemanticError::ExternEntrySymbolConflict { span }
            | SemanticError::SymbolClash { span, .. }
            | SemanticError::InvalidExternType { span, .. }
            | SemanticError::ModuleItemClash { span, .. }
            | SemanticError::ExportOutsideApiFile { span }
            | SemanticError::ExportFromOtherPackage { span, .. }
            | SemanticError::NoSuchItem { span, .. }
            | SemanticError::ExportOfModule { span, .. }
            | SemanticError::ExportNotPub { span, .. }
            | SemanticError::DuplicateExport { span, .. }
            | SemanticError::NotExported { span, .. }
            | SemanticError::NotImported { span, .. }
            | SemanticError::RootName { span, .. }
            | SemanticError::ModuleNotImported { span, .. }
            | SemanticError::ModuleCase { span, .. }
            | SemanticError::PrivateItem { span, .. }
            | SemanticError::InternalModule { span, .. }
            | SemanticError::SelfImport { span, .. }
            | SemanticError::ImportShadowsDeclaration { span, .. }
            | SemanticError::ImportClash { span, .. }
            | SemanticError::AmbiguousGlob { span, .. }
            | SemanticError::NotDefinedInStd { span, .. }
            | SemanticError::ModuleNotValue { span, .. }
            | SemanticError::NotAType { span, .. }
            | SemanticError::NotAValue { span, .. }
            | SemanticError::NamedArgsOnMethod { span }
            | SemanticError::VariableShadowsModule { span, .. }
            | SemanticError::ImplOutsideModule { span, .. }
            | SemanticError::PrivateMember { span, .. }
            | SemanticError::StructNotExported { span, .. }
            | SemanticError::ImportsInSingleFile { span } => Some(*span),
            SemanticError::NoEntryPoint => None,
            SemanticError::ModuleClash { span, .. } => *span,
        }
    }
}

impl SemanticError {
    /// The places an error involves beyond its own span, each with what
    /// happens there, first the error's own span. Empty when the span
    /// alone tells the story.
    pub fn labels(&self) -> Vec<(Span, String)> {
        let pair = |first: Span, first_text: &str, span: Span, text: &str| {
            vec![(span, text.to_owned()), (first, first_text.to_owned())]
        };
        match self {
            SemanticError::DuplicateFunction {
                first_span, span, ..
            }
            | SemanticError::DuplicateOverload {
                first_span, span, ..
            }
            | SemanticError::OverloadNeverChosen {
                first_span, span, ..
            }
            | SemanticError::DuplicateStruct {
                first_span, span, ..
            }
            | SemanticError::NameConflict {
                first_span, span, ..
            } => pair(
                *first_span,
                "first declared here",
                *span,
                "declared again here",
            ),
            SemanticError::NoMatchingOverload {
                candidates, span, ..
            }
            | SemanticError::AmbiguousCall {
                candidates, span, ..
            } => std::iter::once((*span, "called here".to_owned()))
                .chain(
                    candidates
                        .iter()
                        .map(|(signature, at)| (*at, format!("`{signature}` is declared here"))),
                )
                .collect(),
            SemanticError::MultipleEntryPoints { first_span, span } => pair(
                *first_span,
                "the first `#[entry]` function",
                *span,
                "another `#[entry]` function",
            ),
            SemanticError::ConflictingExtern {
                first_span,
                span,
                first_signature,
                signature,
                ..
            } => pair(
                *first_span,
                &format!("declared as `{first_signature}` here"),
                *span,
                &format!("declared as `{signature}` here"),
            ),
            SemanticError::SymbolClash {
                first_span, span, ..
            } => pair(*first_span, "gets the symbol", *span, "gets it too"),
            SemanticError::ImportClash {
                first_span, span, ..
            } => pair(
                *first_span,
                "first imported here",
                *span,
                "imported again here",
            ),
            SemanticError::ImportShadowsDeclaration {
                first_span, span, ..
            } => pair(*first_span, "declared here", *span, "imported here"),
            SemanticError::VariableShadowsModule {
                first_span, span, ..
            } => pair(
                *first_span,
                "the module is imported here",
                *span,
                "the variable",
            ),
            SemanticError::PrivateItem {
                decl_span, span, ..
            }
            | SemanticError::PrivateMember {
                decl_span, span, ..
            } => pair(
                *decl_span,
                "declared here without `pub`",
                *span,
                "used here",
            ),
            SemanticError::ExportNotPub {
                decl_span, span, ..
            } => pair(
                *decl_span,
                "declared here without `pub`",
                *span,
                "exported here",
            ),
            _ => Vec::new(),
        }
    }
}

/// The overloads of a function, for a message: `the candidates are
/// `f(i32)` and `f(u8)``.
fn list_candidates(candidates: &[(String, Span)]) -> String {
    match candidates {
        [] => "it has no overload".to_owned(),
        [only] => format!("the only one is `{}`", only.0),
        _ => format!("the candidates are {}", join_candidates(candidates)),
    }
}

/// `` `f(i32)`, `f(u8)` and `f(str)` ``.
fn join_candidates(candidates: &[(String, Span)]) -> String {
    let quoted: Vec<String> = candidates.iter().map(|(s, _)| format!("`{s}`")).collect();
    match quoted.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// A problem in a program that does not stop its compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// Machine-readable category.
    pub code: &'static str,
    pub message: String,
    pub span: Span,
}

/// An error from lexing or parsing a file, to report at its span.
#[derive(Debug)]
pub enum Diagnosed {
    Lex(LexError),
    Parse(ParseError),
}

impl Diagnosed {
    /// Reports the error with `emitter`.
    pub fn emit(&self, emitter: &crate::driver::diagnostics::Emitter<'_>) {
        match self {
            Diagnosed::Lex(error) => emitter.lex_error(error),
            Diagnosed::Parse(error) => emitter.parse_error(error),
        }
    }
}

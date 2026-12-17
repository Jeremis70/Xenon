//! Parsing of imports, exports, `pub` and type paths.

use xenonc::error::ParseError;
use xenonc::frontend::ast::{ImplMember, ImportKind, Program, StmtKind, TypeExprKind};
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;

fn parse(src: &str) -> Program {
    let tokens = lex(src).expect("lexing should succeed");
    Parser::new(&tokens)
        .parse_program()
        .unwrap_or_else(|error| panic!("{src}\n{error}"))
}

fn parse_error(src: &str) -> ParseError {
    let tokens = lex(src).expect("lexing should succeed");
    match Parser::new(&tokens).parse_program() {
        Ok(_) => panic!("expected a parse error for:\n{src}"),
        Err(error) => error,
    }
}

/// The text a span covers.
fn text(src: &str, error: &ParseError) -> String {
    src[error.span.start..error.span.end].to_owned()
}

#[test]
fn every_import_form_parses() {
    let program = parse(
        "import net;\n\
         import net.tcp as tcp;\n\
         from net.tcp import Socket, Listener as L;\n\
         from std import\n    print,\n    Option, Some, None,\n;\n\
         from geometry import *;\n\
         fn f() {}\n",
    );
    let imports = &program.imports;
    assert_eq!(imports.len(), 5);
    assert_eq!(imports[0].path.dotted(), "net");
    assert!(matches!(
        imports[0].kind,
        ImportKind::Module { alias: None }
    ));
    assert_eq!(imports[1].path.dotted(), "net.tcp");
    match &imports[1].kind {
        ImportKind::Module { alias: Some(alias) } => assert_eq!(alias.name, "tcp"),
        kind => panic!("{kind:?}"),
    }
    match &imports[2].kind {
        ImportKind::Names(names) => {
            let pairs: Vec<_> = names
                .iter()
                .map(|n| (n.name.name.as_str(), n.local().name.as_str()))
                .collect();
            assert_eq!(pairs, [("Socket", "Socket"), ("Listener", "L")]);
        }
        kind => panic!("{kind:?}"),
    }
    match &imports[3].kind {
        ImportKind::Names(names) => assert_eq!(names.len(), 4),
        kind => panic!("{kind:?}"),
    }
    assert!(matches!(imports[4].kind, ImportKind::Glob(_)));
    assert_eq!(program.functions.len(), 1);
}

#[test]
fn from_still_names_fields_and_variables() {
    let program = parse(
        "struct Line { i32 from; }\n\
         fn f() -> i32 { let i32 from = 1; return from; }\n",
    );
    assert_eq!(program.structs[0].fields[0].name, "from");
    assert!(matches!(
        &program.functions[0].body[0].kind,
        StmtKind::VarDecl(binding) if binding.name.as_deref() == Some("from")
    ));
}

#[test]
fn a_forgotten_semicolon_is_reported_after_the_last_name() {
    let src = "from std import\n    print,\n    Option\nfn f() {}\n";
    let error = parse_error(src);
    assert_eq!(error.message, "expected `,` or `;` after `Option`");
    // It points just after `Option`, not at the next line's `fn`.
    assert_eq!(
        error.span.start,
        src.find("Option").unwrap() + "Option".len()
    );

    let src = "import net.tcp as tcp\nfn f() {}\n";
    assert_eq!(parse_error(src).message, "expected `;` after `tcp`");
}

#[test]
fn imports_come_first() {
    let src = "fn f() {}\nimport net;\n";
    let error = parse_error(src);
    assert_eq!(
        error.message,
        "imports must come before every other declaration of the file"
    );
    assert_eq!(text(src, &error), "import net;");

    let src = "struct S {}\nfrom net import x;\n";
    assert_eq!(
        parse_error(src).message,
        "imports must come before every other declaration of the file"
    );
    assert_eq!(
        parse_error("fn f() { import net; }").message,
        "imports must be at the top of the file"
    );
}

#[test]
fn star_stands_alone() {
    for src in ["from m import *, x;", "from m import x, *;"] {
        assert_eq!(
            parse_error(src).message,
            "`*` imports every name already: it cannot be listed with other names",
            "{src}"
        );
    }
    assert_eq!(
        parse_error("from m import ;").message,
        "expected a name to import, found Semicolon"
    );
}

#[test]
fn exports_parse_and_have_no_star() {
    let program = parse("export print from std.io;\nexport write as put from std.io.platform;\n");
    let exports = &program.exports;
    assert_eq!(exports[0].name.name, "print");
    assert_eq!(exports[0].from.dotted(), "std.io");
    assert_eq!(exports[1].public().name, "put");
    assert_eq!(exports[1].from.dotted(), "std.io.platform");

    assert_eq!(
        parse_error("export * from std.io;").message,
        "there is no `export *`: export each name"
    );
    assert_eq!(
        parse_error("export print std.io;").message,
        "expected `,` or `from` after `print`"
    );
    assert_eq!(
        parse_error("export print, * from std.io;").message,
        "there is no `export *`: export each name"
    );
    assert_eq!(
        parse_error("export print from std.io").message,
        "expected `;` after `io`"
    );
}

#[test]
fn export_lists_span_lines_and_rename_each_name() {
    let program = parse(
        "export Map, Set as HashSet, List from std.collections;\n\
         export\n    print,\n    write as put,\nfrom std.io;\n",
    );
    let names: Vec<(&str, &str, String)> = program
        .exports
        .iter()
        .map(|export| {
            (
                export.name.name.as_str(),
                export.public().name.as_str(),
                export.from.dotted(),
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            ("Map", "Map", "std.collections".to_owned()),
            ("Set", "HashSet", "std.collections".to_owned()),
            ("List", "List", "std.collections".to_owned()),
            ("print", "print", "std.io".to_owned()),
            ("write", "put", "std.io".to_owned()),
        ]
    );
    let error = parse_error("export Map\n    Set from std.collections;");
    assert_eq!(error.message, "expected `,` or `from` after `Map`");
    assert_eq!(error.span.start, "export Map".len());
    // An export is a declaration: imports still come before it.
    assert_eq!(
        parse_error("export print from std.io;\nimport net;").message,
        "imports must come before every other declaration of the file"
    );
}

#[test]
fn globals_are_not_supported_yet() {
    for src in [
        "let i32 x = 1;",
        "var i32 x = 1;",
        "fn f() {}\nvar i32 x = 1;",
    ] {
        assert_eq!(
            parse_error(src).message,
            "module-level `let` and `var` (globals) are not supported yet; \
             declare the variable inside a function",
            "{src}"
        );
    }
}

#[test]
fn pub_marks_declarations_and_members() {
    let program = parse(
        "pub struct Rect { pub i32 width; i32 height; }\n\
         impl Rect {\n\
             pub fn area(&self) -> i32 { return self.width * self.height; }\n\
             fn hidden(&self) {}\n\
             pub i32 twice { return self.width * 2; }\n\
         }\n\
         #[entry] pub fn main() {}\n\
         pub extern fn write(i32 fd);\n\
         fn private() {}\n",
    );
    let rect = &program.structs[0];
    assert!(rect.is_pub);
    assert!(rect.fields[0].is_pub);
    assert!(!rect.fields[1].is_pub);
    let members: Vec<bool> = program.impls[0]
        .members
        .iter()
        .map(|member| match member {
            ImplMember::Function(function) => function.is_pub,
            ImplMember::Property(property) => property.is_pub,
        })
        .collect();
    assert_eq!(members, [true, false, true]);
    let functions: Vec<(&str, bool)> = program
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.is_pub))
        .collect();
    assert_eq!(
        functions,
        [("main", true), ("write", true), ("private", false)]
    );
    assert_eq!(program.functions[0].attributes[0].name, "entry");
}

#[test]
fn pub_in_the_wrong_place_is_explained() {
    assert_eq!(
        parse_error("struct R {}\npub impl R {}").message,
        "`pub` goes on the members of an `impl`, not on the `impl` itself"
    );
    assert_eq!(
        parse_error("pub import net;").message,
        "an import cannot be `pub`: it only names something in its own file"
    );
    assert_eq!(
        parse_error("pub export x from m;").message,
        "an `export` line is already public: remove the `pub`"
    );
    assert_eq!(
        parse_error("fn f() { pub let i32 x = 1; }").message,
        "`pub` applies to declarations of a file, not to statements"
    );
}

#[test]
fn types_can_be_named_through_modules() {
    let program = parse("fn f(geo.shapes.Rect r, geo.Point p) -> geo.Point { return p; }");
    let params = &program.functions[0].params;
    assert_eq!(
        params[0].ty.kind,
        TypeExprKind::Path(vec!["geo".into(), "shapes".into(), "Rect".into()])
    );
    assert_eq!(params[0].ty.to_string(), "geo.shapes.Rect");
    assert_eq!(params[0].name.as_deref(), Some("r"));
    assert_eq!(params[1].ty.to_string(), "geo.Point");
}

#[test]
fn an_impl_names_its_type_without_a_path() {
    assert_eq!(
        parse_error("impl geo.Rect {}").message,
        "an `impl` must be in the module of its type: name the type without a path"
    );
}

#[test]
fn a_built_in_type_name_can_start_a_type_path() {
    let program = parse("fn f(i32.Rect r, i32 n) {}");
    let params = &program.functions[0].params;
    assert_eq!(
        params[0].ty.kind,
        TypeExprKind::Path(vec!["i32".into(), "Rect".into()])
    );
    assert_eq!(params[1].ty.to_string(), "i32");
}

#[test]
fn check_program_rejects_imports_instead_of_panicking() {
    use xenonc::error::SemanticError;
    use xenonc::middle::target::TargetSpec;
    use xenonc::middle::typecheck::check_program;
    let program = parse("import util;\n#[entry] fn main() {}\n");
    let result = check_program(&program, &TargetSpec::host());
    assert!(
        matches!(result, Err(SemanticError::ImportsInSingleFile { .. })),
        "{result:?}"
    );
}

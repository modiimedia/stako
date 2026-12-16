use crate::strip::strip;
use crate::{Language, find_comments, position};

fn found(language: Language, src: &str) -> Vec<&str> {
    find_comments(language, src)
        .into_iter()
        .map(|found| &src[found.comment.start..found.comment.end])
        .collect()
}

fn reported(language: Language, src: &str) -> Vec<&str> {
    find_comments(language, src)
        .into_iter()
        .filter(|found| !found.allowed)
        .map(|found| &src[found.comment.start..found.comment.end])
        .collect()
}

fn rust(src: &str) -> Vec<&str> {
    reported(Language::Rust, src)
}

#[test]
fn rust_line_comments() {
    assert_eq!(
        rust("let a = 1; // one\n// two\nlet b = 2;\n"),
        ["// one", "// two"]
    );
}

#[test]
fn rust_block_comments_nest() {
    let src = "let a = /* outer /* inner */ still outer */ 1;\n";
    assert_eq!(rust(src), ["/* outer /* inner */ still outer */"]);
}

#[test]
fn rust_doc_comments_on_plain_items_are_reported() {
    let src = "//! crate docs\n/// item docs\nfn f() {}\n/** block docs */\nfn g() {}\n/*! inner block */\n";
    assert_eq!(
        rust(src),
        [
            "//! crate docs",
            "/// item docs",
            "/** block docs */",
            "/*! inner block */"
        ]
    );
    let kinds: Vec<bool> = find_comments(Language::Rust, src)
        .iter()
        .map(|found| found.comment.doc)
        .collect();
    assert_eq!(kinds, [true, true, true, true]);
}

#[test]
fn rust_quadruple_slash_and_empty_block_are_plain_comments() {
    let docs: Vec<bool> = find_comments(Language::Rust, "//// a\n/**/\n/*** b */\n")
        .iter()
        .map(|found| found.comment.doc)
        .collect();
    assert_eq!(docs, [false, false, false]);
}

#[test]
fn rust_strings_are_not_comments() {
    let src = r##"let a = "// not /* a comment */"; let b = "escaped \" // still string";"##;
    assert!(rust(src).is_empty());
}

#[test]
fn rust_byte_and_c_strings_are_not_comments() {
    let src = r##"let a = b"// bytes"; let b = c"/* c string */"; let c = b'/';"##;
    assert!(rust(src).is_empty());
}

#[test]
fn rust_raw_strings_are_not_comments() {
    let src = r####"let a = r"// raw"; let b = r##"has "quotes" // and slashes"##; let c = r##"a "# inside // here"##; let d = br##"// raw bytes"##; let e = cr##"/* c */"##;"####;
    assert!(rust(src).is_empty());
    let after = r###"let a = r##"x"# // still string "##; // real"###;
    assert_eq!(rust(after), ["// real"]);
}

#[test]
fn rust_raw_identifiers_are_not_raw_strings() {
    assert_eq!(rust("let r#type = 1; // real\n"), ["// real"]);
}

#[test]
fn rust_char_literals_are_not_comments() {
    let src = r##"let a = '"'; // real
let b = '\''; let c = '/'; let d = '\u{2F}'; let e = '\\'; let f = 'é';
let g = "after";"##;
    assert_eq!(rust(src), ["// real"]);
}

#[test]
fn rust_lifetimes_do_not_start_char_literals() {
    let src = "fn f<'a>(x: &'a str) -> &'a str { x } // real\nstruct S<'b>(&'b str); 'outer: loop { break 'outer; }\n";
    assert_eq!(rust(src), ["// real"]);
    let quote_after_lifetime = "fn f<'a>(x: &'a u8) { let c = '\"'; } // real\n";
    assert_eq!(rust(quote_after_lifetime), ["// real"]);
}

#[test]
fn rust_clap_doc_comments_are_allowed() {
    let src = r##"
use clap::{Args, Parser, Subcommand, ValueEnum};

/// The CLI.
#[derive(Parser)]
struct Cli {
    /// A flag.
    #[arg(long)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

/// Commands.
#[derive(Subcommand)]
enum Command {
    /// Start a stack.
    Up {
        /// Its name.
        name: String,
    },
    /** Stop a stack. */
    Down(DownArgs),
}

#[derive(Args)]
struct DownArgs {
    /// Skip the ownership check.
    force: bool,
}

#[derive(Clone, ValueEnum)]
enum Format {
    /// Plain text.
    Text,
}
"##;
    assert!(rust(src).is_empty(), "{:?}", rust(src));
    assert_eq!(found(Language::Rust, src).len(), 8);
}

#[test]
fn rust_schema_doc_comments_are_allowed_with_any_path() {
    let src = r##"
/// A manifest.
#[derive(Debug, schemars::JsonSchema)]
pub struct Manifest {
    /// Schema version.
    pub version: u32,
}

/// Parsed by path.
#[derive(clap::Parser)]
struct Cli {}

/// Imported.
#[derive(JsonSchema)]
enum Kind {
    /// A service.
    Service,
}
"##;
    assert!(rust(src).is_empty(), "{:?}", rust(src));
}

#[test]
fn rust_doc_comments_elsewhere_are_reported() {
    let src = r##"
/// Not a CLI type.
#[derive(Debug, Clone)]
struct Plain {
    /// Field docs.
    field: u8,
}

#[derive(clap::Parser)]
struct Cli {}

impl Cli {
    /// Method docs.
    fn run(&self) {
        // inside an allowed type's impl
    }
}

/// Function docs.
fn helper() {}
"##;
    assert_eq!(
        rust(src),
        [
            "/// Not a CLI type.",
            "/// Field docs.",
            "/// Method docs.",
            "// inside an allowed type's impl",
            "/// Function docs."
        ]
    );
}

#[test]
fn rust_plain_comments_inside_allowed_types_are_reported() {
    let src = "#[derive(clap::Parser)]\nstruct Cli {\n    // plain\n    verbose: bool,\n}\n";
    assert_eq!(rust(src), ["// plain"]);
}

#[test]
fn allow_marker_allows_itself_and_exactly_one_next_comment() {
    let src = "// stako-allow-comment\n// kept on purpose\n// not kept\nfn f() {}\n";
    assert_eq!(rust(src), ["// not kept"]);
    let shell = "# stako-allow-comment\n# kept\n# not kept\n";
    assert_eq!(reported(Language::Shell, shell), ["# not kept"]);
    let toml = "a = 1 # stako-allow-comment\n# kept\n# not kept\n";
    assert_eq!(reported(Language::Toml, toml), ["# not kept"]);
}

#[test]
fn allow_marker_must_be_immediately_followed() {
    let src = "// stako-allow-comment\nlet a = 1;\n// too late\n";
    assert_eq!(rust(src), ["// too late"]);
}

#[test]
fn allow_marker_in_a_string_does_nothing() {
    let src = "let a = \"stako-allow-comment\";\n// reported\n";
    assert_eq!(rust(src), ["// reported"]);
}

#[test]
fn toml_comments() {
    let src = "# top\n[package]\nname = \"x\" # trailing\n";
    assert_eq!(reported(Language::Toml, src), ["# top", "# trailing"]);
}

#[test]
fn toml_strings_are_not_comments() {
    let src = r##"a = "# not"
b = 'also # not'
c = "esc \" # not"
d = """
multi # not
"""
e = '''
literal # not
'''
"quoted # key" = 1
f = 1 # real
"##;
    assert_eq!(reported(Language::Toml, src), ["# real"]);
}

#[test]
fn yaml_comments() {
    let src = r"# top
key: value # trailing
list:
  - a # item
";
    assert_eq!(
        reported(Language::Yaml, src),
        ["# top", "# trailing", "# item"]
    );
}

#[test]
fn yaml_hash_without_space_is_not_a_comment() {
    let src = "url: http://x/#frag\ncolor: red#blue\ntag: a#b # real\n";
    assert_eq!(reported(Language::Yaml, src), ["# real"]);
}

#[test]
fn yaml_quoted_strings_are_not_comments() {
    let src = r##"a: "has # hash"
b: 'single # hash and it''s escaped'
c: ["x # y", 'z # w']
d: "multi
  line # still string"
e: don't # real
"##;
    assert_eq!(reported(Language::Yaml, src), ["# real"]);
}

#[test]
fn yaml_block_scalars_are_not_comments() {
    let src = r##"steps:
  - run: |
      # a shell comment inside the script
      echo "hi"

      # after a blank line
    shell: bash # real one
  - run: >-
      folded # text
  - |
    # sequence block
literal: |+ # header comment
  # body
after: 1 # last
"##;
    assert_eq!(
        reported(Language::Yaml, src),
        ["# real one", "# header comment", "# last"]
    );
}

#[test]
fn shell_comments() {
    let src = "echo hi # trailing\n# whole line\n  # indented\n";
    assert_eq!(
        reported(Language::Shell, src),
        ["# trailing", "# whole line", "# indented"]
    );
}

#[test]
fn shell_shebang_is_allowed() {
    let src = "#!/usr/bin/env bash\n# not allowed\n";
    assert_eq!(reported(Language::Shell, src), ["# not allowed"]);
    assert_eq!(found(Language::Shell, src).len(), 2);
}

#[test]
fn shebang_must_be_on_the_first_line() {
    let src = "\n#!/bin/sh\n";
    assert_eq!(reported(Language::Shell, src), ["#!/bin/sh"]);
}

#[test]
fn shell_quotes_and_escapes_are_not_comments() {
    let src = r##"echo "a # b" 'c # d' $'e \' # f' \# g
echo a#b
"##;
    assert!(reported(Language::Shell, src).is_empty());
}

#[test]
fn shell_parameter_expansions_are_not_comments() {
    let src = r##"echo $# ${#items[@]} ${path#*/} ${path##*/} ${x:-#} "${y#prefix}"
"##;
    assert!(reported(Language::Shell, src).is_empty());
}

#[test]
fn shell_heredoc_bodies_are_not_comments() {
    let src = "cat <<EOF # real\n# body\nEOF\ncat <<-'END'\n\t# body\n\tEND\ncat << \"X\" > out\n# body\nX\ncat <<\\Y\n# body\nY\necho done # after\n";
    assert_eq!(reported(Language::Shell, src), ["# real", "# after"]);
}

#[test]
fn shell_here_strings_and_shifts_are_not_heredocs() {
    let src = "read x <<< \"in\" # one\necho $((1 << 2)) # two\n# three\n";
    assert_eq!(
        reported(Language::Shell, src),
        ["# one", "# two", "# three"]
    );
}

#[test]
fn positions_are_one_based_lines_and_characters() {
    let src = "let é = 1;\n  // here\n";
    let start = find_comments(Language::Rust, src)[0].comment.start;
    let at = position(src, start);
    assert_eq!((at.line, at.column), (2, 3));
}

#[test]
fn languages_are_detected_by_extension_and_shebang() {
    let cases = [
        ("src/main.rs", "", Some(Language::Rust)),
        ("Cargo.toml", "", Some(Language::Toml)),
        ("ci.yml", "", Some(Language::Yaml)),
        ("stako.yaml", "", Some(Language::Yaml)),
        ("scripts/run.sh", "", Some(Language::Shell)),
        ("scripts/run", "#!/bin/sh\n", Some(Language::Shell)),
        (
            "scripts/run",
            "#!/usr/bin/env bash\n",
            Some(Language::Shell),
        ),
        ("scripts/run", "#!/bin/bash -e\n", Some(Language::Shell)),
        ("scripts/run", "#!/usr/bin/env python3\n", None),
        ("scripts/run", "echo hi\n", None),
        ("README.md", "# Title\n", None),
        ("migrations/001_init.sql", "-- x\n", None),
    ];
    for (path, contents, expected) in cases {
        assert_eq!(Language::detect(path, contents), expected, "{path}");
    }
}

#[test]
fn skipped_paths() {
    assert!(crate::files::is_skipped("docs/design.md"));
    assert!(crate::files::is_skipped("docs/notes/a.yaml"));
    assert!(crate::files::is_skipped("target/debug/build.rs"));
    assert!(crate::files::is_skipped("examples/x/target/a.rs"));
    assert!(!crate::files::is_skipped("crates/stako-cli/src/target.rs"));
    assert!(!crate::files::is_skipped("examples/docs/a.rs"));
    assert!(!crate::files::is_skipped("Cargo.toml"));
}

#[test]
fn strip_removes_comment_only_lines_and_trailing_space() {
    let src = "fn f() {\n    // gone\n    let a = 1; // gone too\n\n    let b = 2;\n}\n";
    assert_eq!(
        strip(Language::Rust, src),
        "fn f() {\n    let a = 1;\n\n    let b = 2;\n}\n"
    );
}

#[test]
fn strip_keeps_allowed_comments() {
    let src = "/// Help text.\n#[derive(clap::Parser)]\nstruct Cli {}\n// stako-allow-comment\n// kept\n// dropped\n/// dropped doc\nfn f() {}\n";
    assert_eq!(
        strip(Language::Rust, src),
        "/// Help text.\n#[derive(clap::Parser)]\nstruct Cli {}\n// stako-allow-comment\n// kept\nfn f() {}\n"
    );
}

#[test]
fn strip_keeps_tokens_apart() {
    assert_eq!(
        strip(Language::Rust, "let a/*x*/=/*y*/1;\n"),
        "let a = 1;\n"
    );
    assert_eq!(
        strip(Language::Rust, "let a = /* x */ 1;\n"),
        "let a =  1;\n"
    );
}

#[test]
fn strip_removes_multi_line_block_comments() {
    let src = "fn f() {}\n/*\n * gone\n */\nfn g() {}\n";
    assert_eq!(strip(Language::Rust, src), "fn f() {}\nfn g() {}\n");
}

#[test]
fn strip_leaves_strings_alone() {
    let src = "let a = \"// keep\"; // drop\n";
    assert_eq!(strip(Language::Rust, src), "let a = \"// keep\";\n");
}

#[test]
fn strip_hash_languages() {
    let yaml = "# top\nkey: value # trailing\nrun: |\n  # kept\n";
    assert_eq!(
        strip(Language::Yaml, yaml),
        "key: value\nrun: |\n  # kept\n"
    );
    let toml = "[a] # x\nb = \"#\" # y\n";
    assert_eq!(strip(Language::Toml, toml), "[a]\nb = \"#\"\n");
    let shell = "#!/bin/sh\n# drop\necho $# # drop\ncat <<EOF\n# keep\nEOF\n";
    assert_eq!(
        strip(Language::Shell, shell),
        "#!/bin/sh\necho $#\ncat <<EOF\n# keep\nEOF\n"
    );
}

#[test]
fn strip_handles_crlf_and_missing_final_newline() {
    assert_eq!(
        strip(Language::Toml, "a = 1 # x\r\n# y\r\nb = 2 # z"),
        "a = 1\r\nb = 2"
    );
}

#[test]
fn strip_is_idempotent_and_leaves_nothing_to_report() {
    let src = "// a\nfn f() -> u8 { /* b */ 1 } // c\n/// d\nstruct S;\n";
    let once = strip(Language::Rust, src);
    assert!(rust(&once).is_empty());
    assert_eq!(strip(Language::Rust, &once), once);
    assert!(syn::parse_file(&once).is_ok());
}

// The application's mode packages in load order, as an expression: within a
// rule tier a later package is tried first, and listings that follow package
// order (the MIME types and short names an unknown `--type` lists) start with
// the Org package. The `pere` binary (`main.rs`) builds the application's
// catalog from it, and the library's test fixture catalog
// (`test_fixtures::CATALOG`) includes the same file and appends its test-only
// package. Adding a mode family adds its package here,
// not in the library.
&[
    &packages::ORG,
    &pere_syntax::prog::PROG,
    &pere_modes::BASE,
    &pere_lang::LANG,
    &packages::DIRECTORY,
    &packages::VIEWER,
]

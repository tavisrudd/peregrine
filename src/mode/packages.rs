//! The application's mode packages. The `pere` binary lists them in load
//! order (`crates/pere-bin/src/application_packages.rs`), like the package list of an Emacs
//! init file, and passes the catalog it builds to `peregrine::run`; the
//! library never lists them itself. The packages move with their mode
//! families.

use super::*;
use pere_core::mode::package::{
    FallbackSignature, Interpreter, Magic, ModePackage, Roles, Rules, Signature,
};

pere_core::package_faces! {
    /// The Org package's faces: its modes' icons in the mode line and their
    /// entries in a directory-mode listing, which inherit the icons' faces.
    org_faces;
    /// The Org mode icon in the mode line.
    MODELINE_ICON_ORG "mode-line-icon-org" = own(fg(197, 123, 219));
    /// The Markdown mode icon in the mode line.
    MODELINE_ICON_MARKDOWN "mode-line-icon-markdown" = own(fg(221, 221, 221));
    /// Org files in a directory-mode listing.
    DIRECTORY_ENTRY_ORG "directory-entry-org" = inherits(Index::MODELINE_ICON_ORG, SAME);
    /// Markdown files in a directory-mode listing.
    DIRECTORY_ENTRY_MARKDOWN "directory-entry-markdown" = inherits(Index::MODELINE_ICON_MARKDOWN, SAME);
}

pere_core::package_faces! {
    /// The languages package's faces: its modes' icons in the mode line and their
    /// entries in a directory-mode listing, which inherit the icons' faces.
    lang_faces;
    /// The Rust mode icon in the mode line.
    MODELINE_ICON_RUST "mode-line-icon-rust" = own(fg(222, 143, 74));
    /// The Python mode icon in the mode line.
    MODELINE_ICON_PYTHON "mode-line-icon-python" = own(fg(255, 188, 3));
    /// The JavaScript mode icon in the mode line.
    MODELINE_ICON_JAVASCRIPT "mode-line-icon-javascript" = own(fg(219, 193, 89));
    /// The TypeScript mode icon in the mode line.
    MODELINE_ICON_TYPESCRIPT "mode-line-icon-typescript" = own(fg(90, 153, 215));
    /// The JSON mode icon in the mode line.
    MODELINE_ICON_JSON "mode-line-icon-json" = own(fg(203, 203, 65));
    /// The TOML mode icon in the mode line.
    MODELINE_ICON_TOML "mode-line-icon-toml" = own(fg(156, 66, 33));
    /// The Emacs Lisp mode icon in the mode line.
    MODELINE_ICON_ELISP "mode-line-icon-elisp" = own(fg(157, 116, 198));
    /// Go file icon colour.
    MODELINE_ICON_GO "mode-line-icon-go" = own(fg(0, 173, 216));
    /// C file icon colour.
    MODELINE_ICON_C "mode-line-icon-c" = own(fg(89, 158, 255));
    /// Bash file icon colour.
    MODELINE_ICON_BASH "mode-line-icon-bash" = own(fg(77, 90, 94));
    /// Rust files in a directory-mode listing.
    DIRECTORY_ENTRY_RUST "directory-entry-rust" = inherits(Index::MODELINE_ICON_RUST, SAME);
    /// Python files in a directory-mode listing.
    DIRECTORY_ENTRY_PYTHON "directory-entry-python" = inherits(Index::MODELINE_ICON_PYTHON, SAME);
    /// JavaScript files in a directory-mode listing.
    DIRECTORY_ENTRY_JAVASCRIPT "directory-entry-javascript" = inherits(Index::MODELINE_ICON_JAVASCRIPT, SAME);
    /// TypeScript files in a directory-mode listing.
    DIRECTORY_ENTRY_TYPESCRIPT "directory-entry-typescript" = inherits(Index::MODELINE_ICON_TYPESCRIPT, fg_only(220, 120, 130));
    /// JSON files in a directory-mode listing.
    DIRECTORY_ENTRY_JSON "directory-entry-json" = inherits(Index::MODELINE_ICON_JSON, SAME);
    /// TOML files in a directory-mode listing.
    DIRECTORY_ENTRY_TOML "directory-entry-toml" = inherits(Index::MODELINE_ICON_TOML, fg_only(220, 145, 105));
    /// Emacs Lisp files in a directory-mode listing.
    DIRECTORY_ENTRY_ELISP "directory-entry-elisp" = inherits(Index::MODELINE_ICON_ELISP, SAME);
    /// Go file icon colour.
    DIRECTORY_ENTRY_GO "directory-entry-go" = inherits(Index::MODELINE_ICON_GO, SAME);
    /// C file icon colour.
    DIRECTORY_ENTRY_C "directory-entry-c" = inherits(Index::MODELINE_ICON_C, SAME);
    /// Bash file icon colour.
    DIRECTORY_ENTRY_BASH "directory-entry-bash" = inherits(Index::MODELINE_ICON_BASH, fg_only(155, 175, 180));
}

pere_core::package_faces! {
    /// The base package's faces: its modes' icons in the mode line and their
    /// entries in a directory-mode listing, which inherit the icons' faces.
    base_faces;
    /// Nix file icon colour.
    MODELINE_ICON_NIX "mode-line-icon-nix" = own(fg(126, 186, 228));
    /// Makefile file icon colour.
    MODELINE_ICON_MAKEFILE "mode-line-icon-makefile" = own(fg(109, 128, 134));
    /// Lock file icon colour.
    MODELINE_ICON_LOCK "mode-line-icon-lock" = own(fg(187, 187, 187));
    /// License file icon colour.
    MODELINE_ICON_LICENSE "mode-line-icon-license" = own(fg(208, 191, 65));
    /// Image file icon colour.
    MODELINE_ICON_IMAGE "mode-line-icon-image" = own(fg(160, 116, 196));
    /// Archive file icon colour.
    MODELINE_ICON_ARCHIVE "mode-line-icon-archive" = own(fg(236, 165, 23));
    /// Pdf file icon colour.
    MODELINE_ICON_PDF "mode-line-icon-pdf" = own(fg(179, 11, 0));
    /// Dockerfile file icon colour.
    MODELINE_ICON_DOCKERFILE "mode-line-icon-dockerfile" = own(fg(69, 142, 230));
    /// Css file icon colour.
    MODELINE_ICON_CSS "mode-line-icon-css" = own(fg(102, 51, 153));
    /// Html file icon colour.
    MODELINE_ICON_HTML "mode-line-icon-html" = own(fg(228, 77, 38));
    /// Cpp file icon colour.
    MODELINE_ICON_CPP "mode-line-icon-cpp" = own(fg(81, 154, 186));
    /// XML file icon colour.
    MODELINE_ICON_XML "mode-line-icon-xml" = own(fg(227, 121, 51));
    /// Perl file icon colour.
    MODELINE_ICON_PERL "mode-line-icon-perl" = own(fg(90, 160, 210));
    /// Ruby file icon colour.
    MODELINE_ICON_RUBY "mode-line-icon-ruby" = own(fg(240, 90, 80));
    /// Lua file icon colour.
    MODELINE_ICON_LUA "mode-line-icon-lua" = own(fg(81, 160, 207));
    /// PHP file icon colour.
    MODELINE_ICON_PHP "mode-line-icon-php" = own(fg(160, 116, 196));
    /// Java file icon colour.
    MODELINE_ICON_JAVA "mode-line-icon-java" = own(fg(230, 100, 90));
    /// C# file icon colour.
    MODELINE_ICON_CSHARP "mode-line-icon-csharp" = own(fg(170, 120, 230));
    /// Elixir file icon colour.
    MODELINE_ICON_ELIXIR "mode-line-icon-elixir" = own(fg(180, 130, 220));
    /// Zig file icon colour.
    MODELINE_ICON_ZIG "mode-line-icon-zig" = own(fg(247, 164, 29));
    /// Kotlin file icon colour.
    MODELINE_ICON_KOTLIN "mode-line-icon-kotlin" = own(fg(169, 123, 255));
    /// Swift file icon colour.
    MODELINE_ICON_SWIFT "mode-line-icon-swift" = own(fg(240, 81, 56));
    /// Scala file icon colour.
    MODELINE_ICON_SCALA "mode-line-icon-scala" = own(fg(235, 90, 85));
    /// Dart file icon colour.
    MODELINE_ICON_DART "mode-line-icon-dart" = own(fg(64, 196, 255));
    /// Every other mode's icon in the mode line.
    MODELINE_ICON_OTHER "mode-line-icon-other" = own(fg(164, 164, 164));
    /// Nix file icon colour.
    DIRECTORY_ENTRY_NIX "directory-entry-nix" = inherits(Index::MODELINE_ICON_NIX, SAME);
    /// Makefile file icon colour.
    DIRECTORY_ENTRY_MAKEFILE "directory-entry-makefile" = inherits(Index::MODELINE_ICON_MAKEFILE, fg_only(150, 177, 185));
    /// Lock file icon colour.
    DIRECTORY_ENTRY_LOCK "directory-entry-lock" = inherits(Index::MODELINE_ICON_LOCK, SAME);
    /// License file icon colour.
    DIRECTORY_ENTRY_LICENSE "directory-entry-license" = inherits(Index::MODELINE_ICON_LICENSE, SAME);
    /// Image file icon colour.
    DIRECTORY_ENTRY_IMAGE "directory-entry-image" = inherits(Index::MODELINE_ICON_IMAGE, SAME);
    /// Archive file icon colour.
    DIRECTORY_ENTRY_ARCHIVE "directory-entry-archive" = inherits(Index::MODELINE_ICON_ARCHIVE, SAME);
    /// Pdf file icon colour.
    DIRECTORY_ENTRY_PDF "directory-entry-pdf" = inherits(Index::MODELINE_ICON_PDF, fg_only(245, 115, 105));
    /// Dockerfile file icon colour.
    DIRECTORY_ENTRY_DOCKERFILE "directory-entry-dockerfile" = inherits(Index::MODELINE_ICON_DOCKERFILE, SAME);
    /// Css file icon colour.
    DIRECTORY_ENTRY_CSS "directory-entry-css" = inherits(Index::MODELINE_ICON_CSS, fg_only(185, 145, 230));
    /// Html file icon colour.
    DIRECTORY_ENTRY_HTML "directory-entry-html" = inherits(Index::MODELINE_ICON_HTML, fg_only(240, 105, 70));
    /// Cpp file icon colour.
    DIRECTORY_ENTRY_CPP "directory-entry-cpp" = inherits(Index::MODELINE_ICON_CPP, SAME);
    /// XML file icon colour.
    DIRECTORY_ENTRY_XML "directory-entry-xml" = inherits(Index::MODELINE_ICON_XML, SAME);
    /// Perl file icon colour.
    DIRECTORY_ENTRY_PERL "directory-entry-perl" = inherits(Index::MODELINE_ICON_PERL, SAME);
    /// Ruby file icon colour.
    DIRECTORY_ENTRY_RUBY "directory-entry-ruby" = inherits(Index::MODELINE_ICON_RUBY, SAME);
    /// Lua file icon colour.
    DIRECTORY_ENTRY_LUA "directory-entry-lua" = inherits(Index::MODELINE_ICON_LUA, SAME);
    /// PHP file icon colour.
    DIRECTORY_ENTRY_PHP "directory-entry-php" = inherits(Index::MODELINE_ICON_PHP, SAME);
    /// Java file icon colour.
    DIRECTORY_ENTRY_JAVA "directory-entry-java" = inherits(Index::MODELINE_ICON_JAVA, SAME);
    /// C# file icon colour.
    DIRECTORY_ENTRY_CSHARP "directory-entry-csharp" = inherits(Index::MODELINE_ICON_CSHARP, SAME);
    /// Elixir file icon colour.
    DIRECTORY_ENTRY_ELIXIR "directory-entry-elixir" = inherits(Index::MODELINE_ICON_ELIXIR, SAME);
    /// Zig file icon colour.
    DIRECTORY_ENTRY_ZIG "directory-entry-zig" = inherits(Index::MODELINE_ICON_ZIG, SAME);
    /// Kotlin file icon colour.
    DIRECTORY_ENTRY_KOTLIN "directory-entry-kotlin" = inherits(Index::MODELINE_ICON_KOTLIN, SAME);
    /// Swift file icon colour.
    DIRECTORY_ENTRY_SWIFT "directory-entry-swift" = inherits(Index::MODELINE_ICON_SWIFT, SAME);
    /// Scala file icon colour.
    DIRECTORY_ENTRY_SCALA "directory-entry-scala" = inherits(Index::MODELINE_ICON_SCALA, SAME);
    /// Dart file icon colour.
    DIRECTORY_ENTRY_DART "directory-entry-dart" = inherits(Index::MODELINE_ICON_DART, SAME);
    /// Other files in a directory-mode listing.
    DIRECTORY_ENTRY_OTHER "directory-entry-other" = inherits(Index::MODELINE_ICON_OTHER, SAME);
}

pere_core::package_faces! {
    /// The directory package's faces.
    directory_faces;
    /// Directories in a directory-mode listing.
    DIRECTORY_ENTRY_DIRECTORY "directory-entry-directory" = inherits_core(
        crate::faces::LINK,
        FaceAttributes {
            attrs_mask: Face::UNDERLINE,
            ..SAME
        },
    );
}

/// An interpreter named exactly, with no version.
const fn exact(name: &'static str, mode: &'static MajorMode) -> Interpreter {
    Interpreter {
        name,
        versioned: false,
        mode,
    }
}

const fn image(prefix: &'static [u8]) -> FallbackSignature {
    FallbackSignature {
        after: &FUNDAMENTAL_MODE,
        signature: Signature::Prefix(prefix),
        mode: &IMAGE_MODE,
    }
}

/// The base package: the fundamental, text, programming, special,
/// configuration and YAML modes, the icon-only modes, the languages a bundled
/// syntax highlights, diff and the commit buffer.
pub static BASE: ModePackage = ModePackage {
    name: "core/base",
    modes: &[
        &FUNDAMENTAL_MODE,
        &NIX_MODE,
        &MAKEFILE_MODE,
        &LOCK_MODE,
        &LICENSE_MODE,
        &IMAGE_MODE,
        &ARCHIVE_MODE,
        &PDF_MODE,
        &DOCKERFILE_MODE,
        &CSS_MODE,
        &HTML_MODE,
        &CPP_MODE,
        &GO_MODULE_MODE,
        &TEXT_MODE,
        &YAML_MODE,
        &CONF_MODE,
        &PROG_MODE,
        &SPECIAL_MODE,
        &GIT_SHOW_MODE,
        &XML_MODE,
        &PERL_MODE,
        &RUBY_MODE,
        &LUA_MODE,
        &PHP_MODE,
        &JAVA_MODE,
        &CSHARP_MODE,
        &ELIXIR_MODE,
        &HEEX_MODE,
        &TCL_MODE,
        &SINGULAR_MODE,
        &AWK_MODE,
        &SCHEME_MODE,
        &LISP_MODE,
        &CMAKE_MODE,
        &FORTRAN_MODE,
        &F90_MODE,
        &PASCAL_MODE,
        &ASM_MODE,
        &DIFF_MODE,
        &RST_MODE,
        &BAT_MODE,
        &BIBTEX_MODE,
        &NROFF_MODE,
        &VHDL_MODE,
        &VERILOG_MODE,
        &ZIG_MODE,
        &KOTLIN_MODE,
        &SWIFT_MODE,
        &SCALA_MODE,
        &DART_MODE,
        &JULIA_MODE,
        &OCAML_MODE,
        &FSHARP_MODE,
        &ERLANG_MODE,
        &CLOJURE_MODE,
        &ELM_MODE,
        &NIM_MODE,
        &CRYSTAL_MODE,
        &R_MODE,
        &GROOVY_MODE,
        &TERRAFORM_MODE,
        &PROTOBUF_MODE,
        &GRAPHQL_MODE,
        &SOLIDITY_MODE,
        &SVELTE_MODE,
        &VUE_MODE,
        &POWERSHELL_MODE,
        &FISH_MODE,
        &TYPST_MODE,
        &SASS_MODE,
        &COFFEE_MODE,
        &D_MODE,
        &PUPPET_MODE,
        &RACKET_MODE,
        &GLSL_MODE,
        &WGSL_MODE,
        &JSONNET_MODE,
        &ODIN_MODE,
        &CYTHON_MODE,
        &STARLARK_MODE,
        &SNAKEMAKE_MODE,
        &XONSH_MODE,
    ],
    rules: Rules {
        virtual_paths: &[(Pattern::Commit, &GIT_SHOW_MODE)],
        names: &[
            (Pattern::Name("LICENSE"), &LICENSE_MODE),
            (Pattern::Name("Dockerfile"), &DOCKERFILE_MODE),
            (Pattern::Name("go.mod"), &GO_MODULE_MODE),
            (Pattern::Name("go.sum"), &GO_MODULE_MODE),
            (Pattern::Name("go.work"), &GO_MODULE_MODE),
            (Pattern::Name("BUILD"), &STARLARK_MODE),
            (Pattern::Name("WORKSPACE"), &STARLARK_MODE),
            (Pattern::Name("Tiltfile"), &STARLARK_MODE),
            (Pattern::Name("Snakefile"), &SNAKEMAKE_MODE),
            (Pattern::Name(".xonshrc"), &XONSH_MODE),
            (Pattern::Name("Gemfile"), &RUBY_MODE),
            (Pattern::Name("Rakefile"), &RUBY_MODE),
            (Pattern::Name("Capfile"), &RUBY_MODE),
            (Pattern::Name("Thorfile"), &RUBY_MODE),
            (Pattern::Name("Puppetfile"), &RUBY_MODE),
            (Pattern::Name("Berksfile"), &RUBY_MODE),
            (Pattern::Name("Brewfile"), &RUBY_MODE),
            (Pattern::Name("Fastfile"), &RUBY_MODE),
            (Pattern::Name("Vagrantfile"), &RUBY_MODE),
            (Pattern::Name("Guardfile"), &RUBY_MODE),
            (Pattern::Name("Podfile"), &RUBY_MODE),
            (Pattern::Name(".php_cs"), &PHP_MODE),
            (Pattern::Name(".php_cs.dist"), &PHP_MODE),
            (Pattern::Name("mix.lock"), &ELIXIR_MODE),
            (Pattern::Name(".guile"), &SCHEME_MODE),
            (Pattern::Name("CMakeLists.txt"), &CMAKE_MODE),
            (Pattern::Name("Jenkinsfile"), &GROOVY_MODE),
            (Pattern::Name("Containerfile"), &DOCKERFILE_MODE),
            (Pattern::Name(".lock"), &LOCK_MODE),
            (Pattern::Name(".env"), &CONF_MODE),
            (Pattern::Name(".editorconfig"), &CONF_MODE),
            (Pattern::Name(".gitconfig"), &CONF_MODE),
            (Pattern::Name(".gitmodules"), &CONF_MODE),
            (Pattern::Name(".yarnrc"), &CONF_MODE),
            (Pattern::Name("config"), &CONF_MODE),
            (Pattern::Name("Pipfile"), &CONF_MODE),
            (Pattern::Name("flake8"), &CONF_MODE),
            (Pattern::Name(".flake8"), &CONF_MODE),
            (Pattern::Name("hgrc"), &CONF_MODE),
            (Pattern::Name(".hgrc"), &CONF_MODE),
            (Pattern::Name("wgetrc"), &CONF_MODE),
            (Pattern::Name(".wgetrc"), &CONF_MODE),
            (Pattern::Name(".gnokiirc"), &CONF_MODE),
            (Pattern::Name("mime.types"), &CONF_MODE),
            (Pattern::Name(".mime.types"), &CONF_MODE),
            (Pattern::Name(".mailmap"), &CONF_MODE),
            (Pattern::Name("Xdefaults"), &CONF_MODE),
            (Pattern::Name(".Xdefaults"), &CONF_MODE),
            (Pattern::Name("Xresources"), &CONF_MODE),
            (Pattern::Name(".Xresources"), &CONF_MODE),
            (Pattern::Name("Xres"), &CONF_MODE),
            (Pattern::Name(".Xres"), &CONF_MODE),
        ],
        name_globs: &[
            (Pattern::NameGlob("*Makefile"), &MAKEFILE_MODE),
            (Pattern::NameGlob("*makefile"), &MAKEFILE_MODE),
            (Pattern::NameGlob("*npmrc"), &CONF_MODE),
            (Pattern::NameGlob("kde*rc"), &CONF_MODE),
        ],
        path_globs: &[
            (Pattern::PathGlob("/etc/DIR_COLORS"), &CONF_MODE),
            (Pattern::PathGlob("/etc/ethers"), &CONF_MODE),
            (Pattern::PathGlob("/etc/fstab"), &CONF_MODE),
            (Pattern::PathGlob("/etc/*hosts"), &CONF_MODE),
            (Pattern::PathGlob("/etc/hosts.*"), &CONF_MODE),
            (Pattern::PathGlob("/etc/lesskey"), &CONF_MODE),
            (Pattern::PathGlob("/etc/login.defs"), &CONF_MODE),
            (Pattern::PathGlob("/etc/logindevperm"), &CONF_MODE),
            (Pattern::PathGlob("/etc/magic"), &CONF_MODE),
            (Pattern::PathGlob("/etc/mtab"), &CONF_MODE),
            (Pattern::PathGlob("/etc/pam.d/*"), &CONF_MODE),
            (Pattern::PathGlob("/etc/permissions"), &CONF_MODE),
            (Pattern::PathGlob("/etc/permissions.d/*"), &CONF_MODE),
            (Pattern::PathGlob("/etc/protocols"), &CONF_MODE),
            (Pattern::PathGlob("/etc/rpc"), &CONF_MODE),
            (Pattern::PathGlob("/etc/services"), &CONF_MODE),
            (Pattern::PathGlob("/etc/acpi/*"), &CONF_MODE),
            (Pattern::PathGlob("/etc/acpid/*"), &CONF_MODE),
            (Pattern::PathGlob("/etc/aliases"), &CONF_MODE),
            (Pattern::PathGlob("/etc/aliases.d/*"), &CONF_MODE),
            (Pattern::PathGlob("/etc/default/*"), &CONF_MODE),
            (Pattern::PathGlob("/etc/group"), &CONF_MODE),
            (Pattern::PathGlob("/etc/group-"), &CONF_MODE),
            (Pattern::PathGlob("/etc/inittab"), &CONF_MODE),
            (Pattern::PathGlob("/etc/passwd"), &CONF_MODE),
            (Pattern::PathGlob("/etc/passwd-"), &CONF_MODE),
            (Pattern::PathGlob("/etc/shadow"), &CONF_MODE),
            (Pattern::PathGlob("/etc/shadow-"), &CONF_MODE),
            (Pattern::PathGlob("/etc/sysconfig/*"), &CONF_MODE),
        ],
        extensions: &[
            (Pattern::Extension("txt"), &TEXT_MODE),
            (Pattern::Extension("article"), &TEXT_MODE),
            (Pattern::Extension("letter"), &TEXT_MODE),
            (Pattern::Extension("yaml"), &YAML_MODE),
            (Pattern::Extension("yml"), &YAML_MODE),
            (Pattern::Extension("conf"), &CONF_MODE),
            (Pattern::Extension("ini"), &CONF_MODE),
            (Pattern::Extension("cfg"), &CONF_MODE),
            (Pattern::Extension("properties"), &CONF_MODE),
            (Pattern::Extension("desktop"), &CONF_MODE),
            (Pattern::Extension("service"), &CONF_MODE),
            (Pattern::Extension("socket"), &CONF_MODE),
            (Pattern::Extension("timer"), &CONF_MODE),
            (Pattern::Extension("target"), &CONF_MODE),
            (Pattern::Extension("mount"), &CONF_MODE),
            (Pattern::Extension("automount"), &CONF_MODE),
            (Pattern::Extension("network"), &CONF_MODE),
            (Pattern::Extension("netdev"), &CONF_MODE),
            (Pattern::Extension("dockerfile"), &DOCKERFILE_MODE),
            (Pattern::Extension("lst"), &CONF_MODE),
            (Pattern::Extension("reg"), &CONF_MODE),
            (Pattern::Extension("la"), &CONF_MODE),
            (Pattern::Extension("ppd"), &CONF_MODE),
            (Pattern::Extension("mk"), &MAKEFILE_MODE),
            (Pattern::Extension("make"), &MAKEFILE_MODE),
            (Pattern::Extension("am"), &MAKEFILE_MODE),
            (Pattern::Extension("nix"), &NIX_MODE),
            (Pattern::Extension("lock"), &LOCK_MODE),
            (Pattern::Extension("png"), &IMAGE_MODE),
            (Pattern::Extension("jpg"), &IMAGE_MODE),
            (Pattern::Extension("jpeg"), &IMAGE_MODE),
            (Pattern::Extension("gif"), &IMAGE_MODE),
            (Pattern::Extension("webp"), &IMAGE_MODE),
            (Pattern::Extension("svg"), &IMAGE_MODE),
            (Pattern::Extension("svgz"), &IMAGE_MODE),
            (Pattern::Extension("tif"), &IMAGE_MODE),
            (Pattern::Extension("tiff"), &IMAGE_MODE),
            (Pattern::Extension("bmp"), &IMAGE_MODE),
            (Pattern::Extension("ico"), &IMAGE_MODE),
            (Pattern::Extension("avif"), &IMAGE_MODE),
            (Pattern::Extension("heic"), &IMAGE_MODE),
            (Pattern::Extension("pbm"), &IMAGE_MODE),
            (Pattern::Extension("pgm"), &IMAGE_MODE),
            (Pattern::Extension("ppm"), &IMAGE_MODE),
            (Pattern::Extension("pnm"), &IMAGE_MODE),
            (Pattern::Extension("xpm"), &IMAGE_MODE),
            (Pattern::Extension("xbm"), &IMAGE_MODE),
            (Pattern::Extension("zip"), &ARCHIVE_MODE),
            (Pattern::Extension("gz"), &ARCHIVE_MODE),
            (Pattern::Extension("xz"), &ARCHIVE_MODE),
            (Pattern::Extension("bz2"), &ARCHIVE_MODE),
            (Pattern::Extension("tar"), &ARCHIVE_MODE),
            (Pattern::Extension("7z"), &ARCHIVE_MODE),
            (Pattern::Extension("jar"), &ARCHIVE_MODE),
            (Pattern::Extension("war"), &ARCHIVE_MODE),
            (Pattern::Extension("ear"), &ARCHIVE_MODE),
            (Pattern::Extension("xpi"), &ARCHIVE_MODE),
            (Pattern::Extension("oxt"), &ARCHIVE_MODE),
            (Pattern::Extension("rar"), &ARCHIVE_MODE),
            (Pattern::Extension("cbr"), &ARCHIVE_MODE),
            (Pattern::Extension("lzh"), &ARCHIVE_MODE),
            (Pattern::Extension("lha"), &ARCHIVE_MODE),
            (Pattern::Extension("deb"), &ARCHIVE_MODE),
            (Pattern::Extension("ipk"), &ARCHIVE_MODE),
            (Pattern::Extension("opk"), &ARCHIVE_MODE),
            (Pattern::Extension("pdf"), &PDF_MODE),
            (Pattern::Extension("css"), &CSS_MODE),
            (Pattern::Extension("scss"), &CSS_MODE),
            (Pattern::Extension("less"), &CSS_MODE),
            (Pattern::Extension("html"), &HTML_MODE),
            (Pattern::Extension("htm"), &HTML_MODE),
            (Pattern::Extension("shtml"), &HTML_MODE),
            (Pattern::Extension("xhtml"), &HTML_MODE),
            (Pattern::Extension("cpp"), &CPP_MODE),
            (Pattern::Extension("cc"), &CPP_MODE),
            (Pattern::Extension("cxx"), &CPP_MODE),
            (Pattern::Extension("hpp"), &CPP_MODE),
            (Pattern::Extension("pyx"), &CYTHON_MODE),
            (Pattern::Extension("pxd"), &CYTHON_MODE),
            (Pattern::Extension("pxi"), &CYTHON_MODE),
            (Pattern::Extension("bzl"), &STARLARK_MODE),
            (Pattern::Extension("bazel"), &STARLARK_MODE),
            (Pattern::NameGlob("*.star"), &STARLARK_MODE),
            (Pattern::Extension("smk"), &SNAKEMAKE_MODE),
            (Pattern::Extension("xsh"), &XONSH_MODE),
            (Pattern::Extension("xml"), &XML_MODE),
            (Pattern::Extension("xsl"), &XML_MODE),
            (Pattern::Extension("xslt"), &XML_MODE),
            (Pattern::Extension("xsd"), &XML_MODE),
            (Pattern::Extension("rng"), &XML_MODE),
            (Pattern::Extension("rss"), &XML_MODE),
            (Pattern::Extension("atom"), &XML_MODE),
            (Pattern::Extension("plist"), &XML_MODE),
            (Pattern::Extension("slnx"), &XML_MODE),
            (Pattern::Extension("dbk"), &XML_MODE),
            (Pattern::Extension("wsdl"), &XML_MODE),
            (Pattern::Extension("pl"), &PERL_MODE),
            (Pattern::NameGlob("*.pm"), &PERL_MODE),
            (Pattern::Extension("perl"), &PERL_MODE),
            (Pattern::Extension("pod"), &PERL_MODE),
            (Pattern::Extension("al"), &PERL_MODE),
            (Pattern::Extension("rb"), &RUBY_MODE),
            (Pattern::Extension("rbw"), &RUBY_MODE),
            (Pattern::Extension("ru"), &RUBY_MODE),
            (Pattern::Extension("rake"), &RUBY_MODE),
            (Pattern::Extension("thor"), &RUBY_MODE),
            (Pattern::Extension("gemspec"), &RUBY_MODE),
            (Pattern::Extension("podspec"), &RUBY_MODE),
            (Pattern::Extension("jbuilder"), &RUBY_MODE),
            (Pattern::Extension("rabl"), &RUBY_MODE),
            (Pattern::Extension("axlsx"), &RUBY_MODE),
            (Pattern::Extension("lua"), &LUA_MODE),
            (Pattern::Extension("php"), &PHP_MODE),
            (Pattern::Extension("php3"), &PHP_MODE),
            (Pattern::Extension("php4"), &PHP_MODE),
            (Pattern::Extension("php5"), &PHP_MODE),
            (Pattern::Extension("phps"), &PHP_MODE),
            (Pattern::Extension("phtml"), &PHP_MODE),
            (Pattern::Extension("java"), &JAVA_MODE),
            (Pattern::Extension("cs"), &CSHARP_MODE),
            (Pattern::Extension("ex"), &ELIXIR_MODE),
            (Pattern::Extension("exs"), &ELIXIR_MODE),
            (Pattern::Extension("elixir"), &ELIXIR_MODE),
            (Pattern::Extension("heex"), &HEEX_MODE),
            (Pattern::Extension("leex"), &HEEX_MODE),
            (Pattern::Extension("eex"), &HEEX_MODE),
            (Pattern::Extension("tcl"), &TCL_MODE),
            (Pattern::Extension("itcl"), &TCL_MODE),
            (Pattern::Extension("exp"), &TCL_MODE),
            (Pattern::Extension("itk"), &TCL_MODE),
            (Pattern::Extension("sing"), &SINGULAR_MODE),
            (Pattern::Extension("awk"), &AWK_MODE),
            (Pattern::Extension("scm"), &SCHEME_MODE),
            (Pattern::Extension("sls"), &SCHEME_MODE),
            (Pattern::Extension("sld"), &SCHEME_MODE),
            (Pattern::Extension("stk"), &SCHEME_MODE),
            (Pattern::Extension("ss"), &SCHEME_MODE),
            (Pattern::Extension("sch"), &SCHEME_MODE),
            (Pattern::Extension("oak"), &SCHEME_MODE),
            (Pattern::Extension("l"), &LISP_MODE),
            (Pattern::Extension("lisp"), &LISP_MODE),
            (Pattern::Extension("lsp"), &LISP_MODE),
            (Pattern::Extension("asd"), &LISP_MODE),
            (Pattern::Extension("cmake"), &CMAKE_MODE),
            (Pattern::Extension("f"), &FORTRAN_MODE),
            (Pattern::Extension("f90"), &F90_MODE),
            (Pattern::Extension("f95"), &F90_MODE),
            (Pattern::Extension("f03"), &F90_MODE),
            (Pattern::Extension("f08"), &F90_MODE),
            (Pattern::Extension("p"), &PASCAL_MODE),
            (Pattern::Extension("pas"), &PASCAL_MODE),
            (Pattern::Extension("dpr"), &PASCAL_MODE),
            (Pattern::NameGlob("*.s"), &ASM_MODE),
            (Pattern::NameGlob("*.S"), &ASM_MODE),
            (Pattern::Extension("asm"), &ASM_MODE),
            (Pattern::Extension("diff"), &DIFF_MODE),
            (Pattern::Extension("diffs"), &DIFF_MODE),
            (Pattern::Extension("patch"), &DIFF_MODE),
            (Pattern::Extension("rej"), &DIFF_MODE),
            (Pattern::Extension("dif"), &DIFF_MODE),
            (Pattern::Extension("pat"), &DIFF_MODE),
            (Pattern::Extension("rst"), &RST_MODE),
            (Pattern::Extension("bat"), &BAT_MODE),
            (Pattern::Extension("cmd"), &BAT_MODE),
            (Pattern::Extension("bib"), &BIBTEX_MODE),
            (Pattern::Extension("bst"), &BIBTEX_MODE),
            (Pattern::Extension("man"), &NROFF_MODE),
            (Pattern::Extension("me"), &NROFF_MODE),
            (Pattern::Extension("mm"), &NROFF_MODE),
            (Pattern::Extension("vhd"), &VHDL_MODE),
            (Pattern::Extension("vhdl"), &VHDL_MODE),
            (Pattern::Extension("v"), &VERILOG_MODE),
            (Pattern::Extension("vh"), &VERILOG_MODE),
            (Pattern::Extension("sv"), &VERILOG_MODE),
            (Pattern::Extension("svh"), &VERILOG_MODE),
            (Pattern::Extension("zig"), &ZIG_MODE),
            (Pattern::Extension("zon"), &ZIG_MODE),
            (Pattern::Extension("kt"), &KOTLIN_MODE),
            (Pattern::Extension("kts"), &KOTLIN_MODE),
            (Pattern::Extension("swift"), &SWIFT_MODE),
            (Pattern::Extension("scala"), &SCALA_MODE),
            (Pattern::Extension("sc"), &SCALA_MODE),
            (Pattern::Extension("sbt"), &SCALA_MODE),
            (Pattern::Extension("dart"), &DART_MODE),
            (Pattern::Extension("jl"), &JULIA_MODE),
            (Pattern::Extension("ml"), &OCAML_MODE),
            (Pattern::Extension("mli"), &OCAML_MODE),
            (Pattern::Extension("fs"), &FSHARP_MODE),
            (Pattern::Extension("fsi"), &FSHARP_MODE),
            (Pattern::Extension("fsx"), &FSHARP_MODE),
            (Pattern::Extension("erl"), &ERLANG_MODE),
            (Pattern::Extension("hrl"), &ERLANG_MODE),
            (Pattern::Extension("clj"), &CLOJURE_MODE),
            (Pattern::Extension("cljs"), &CLOJURE_MODE),
            (Pattern::Extension("cljc"), &CLOJURE_MODE),
            (Pattern::Extension("edn"), &CLOJURE_MODE),
            (Pattern::Extension("elm"), &ELM_MODE),
            (Pattern::Extension("nim"), &NIM_MODE),
            (Pattern::Extension("nims"), &NIM_MODE),
            (Pattern::Extension("nimble"), &NIM_MODE),
            (Pattern::NameGlob("*.cr"), &CRYSTAL_MODE),
            (Pattern::NameGlob("*.r"), &R_MODE),
            (Pattern::NameGlob("*.R"), &R_MODE),
            (Pattern::Extension("groovy"), &GROOVY_MODE),
            (Pattern::Extension("gradle"), &GROOVY_MODE),
            (Pattern::Extension("gvy"), &GROOVY_MODE),
            (Pattern::Extension("tf"), &TERRAFORM_MODE),
            (Pattern::Extension("tfvars"), &TERRAFORM_MODE),
            (Pattern::Extension("hcl"), &TERRAFORM_MODE),
            (Pattern::Extension("proto"), &PROTOBUF_MODE),
            (Pattern::Extension("graphql"), &GRAPHQL_MODE),
            (Pattern::Extension("gql"), &GRAPHQL_MODE),
            (Pattern::Extension("sol"), &SOLIDITY_MODE),
            (Pattern::Extension("svelte"), &SVELTE_MODE),
            (Pattern::Extension("vue"), &VUE_MODE),
            (Pattern::Extension("ps1"), &POWERSHELL_MODE),
            (Pattern::Extension("psm1"), &POWERSHELL_MODE),
            (Pattern::Extension("psd1"), &POWERSHELL_MODE),
            (Pattern::Extension("fish"), &FISH_MODE),
            (Pattern::Extension("typ"), &TYPST_MODE),
            (Pattern::Extension("sass"), &SASS_MODE),
            (Pattern::Extension("coffee"), &COFFEE_MODE),
            (Pattern::Extension("d"), &D_MODE),
            (Pattern::Extension("di"), &D_MODE),
            (Pattern::Extension("pp"), &PUPPET_MODE),
            (Pattern::Extension("rkt"), &RACKET_MODE),
            (Pattern::Extension("glsl"), &GLSL_MODE),
            (Pattern::Extension("vert"), &GLSL_MODE),
            (Pattern::Extension("frag"), &GLSL_MODE),
            (Pattern::Extension("geom"), &GLSL_MODE),
            (Pattern::Extension("comp"), &GLSL_MODE),
            (Pattern::Extension("tesc"), &GLSL_MODE),
            (Pattern::Extension("tese"), &GLSL_MODE),
            (Pattern::Extension("wgsl"), &WGSL_MODE),
            (Pattern::Extension("jsonnet"), &JSONNET_MODE),
            (Pattern::Extension("libsonnet"), &JSONNET_MODE),
            (Pattern::Extension("odin"), &ODIN_MODE),
            (Pattern::Extension("hh"), &CPP_MODE),
            (Pattern::Extension("hxx"), &CPP_MODE),
            (Pattern::Extension("h++"), &CPP_MODE),
            (Pattern::Extension("c++"), &CPP_MODE),
            (Pattern::Extension("ii"), &CPP_MODE),
        ],
        late_globs: &[
            (Pattern::NameGlob("conf"), &CONF_MODE),
            (Pattern::NameGlob("conf.*"), &CONF_MODE),
            (Pattern::NameGlob("*.conf.*"), &CONF_MODE),
            (Pattern::NameGlob("cfg"), &CONF_MODE),
            (Pattern::NameGlob("cfg.*"), &CONF_MODE),
            (Pattern::NameGlob("*.cfg.*"), &CONF_MODE),
            (Pattern::NameGlob("config.*"), &CONF_MODE),
            (Pattern::NameGlob("*.config"), &CONF_MODE),
            (Pattern::NameGlob("*.config.*"), &CONF_MODE),
            (Pattern::NameGlob("cf"), &CONF_MODE),
            (Pattern::NameGlob("cf.*"), &CONF_MODE),
            (Pattern::NameGlob("*.cf"), &CONF_MODE),
            (Pattern::NameGlob("*.cf.*"), &CONF_MODE),
            (Pattern::NameGlob("Dockerfile.*"), &DOCKERFILE_MODE),
            (Pattern::NameGlob("Containerfile.*"), &DOCKERFILE_MODE),
            (Pattern::NameGlob("*.html.*"), &HTML_MODE),
            (Pattern::NameGlob("*.htm.*"), &HTML_MODE),
            (Pattern::NameGlob("*.shtml.*"), &HTML_MODE),
            (Pattern::NameGlob("*.xhtml.*"), &HTML_MODE),
            (Pattern::NameGlob("*.1"), &NROFF_MODE),
            (Pattern::NameGlob("*.2"), &NROFF_MODE),
            (Pattern::NameGlob("*.3"), &NROFF_MODE),
            (Pattern::NameGlob("*.4"), &NROFF_MODE),
            (Pattern::NameGlob("*.5"), &NROFF_MODE),
            (Pattern::NameGlob("*.6"), &NROFF_MODE),
            (Pattern::NameGlob("*.7"), &NROFF_MODE),
            (Pattern::NameGlob("*.8"), &NROFF_MODE),
            (Pattern::NameGlob("*.9"), &NROFF_MODE),
        ],
    },
    mime_types: &[
        ("text/plain", &TEXT_MODE),
        ("application/yaml", &YAML_MODE),
        ("application/x-yaml", &YAML_MODE),
        ("text/yaml", &YAML_MODE),
        ("text/x-yaml", &YAML_MODE),
    ],
    interpreters: &[
        Interpreter {
            name: "ruby",
            versioned: true,
            mode: &RUBY_MODE,
        },
        Interpreter {
            name: "jruby",
            versioned: true,
            mode: &RUBY_MODE,
        },
        Interpreter {
            name: "rbx",
            versioned: false,
            mode: &RUBY_MODE,
        },
        Interpreter {
            name: "perl",
            versioned: true,
            mode: &PERL_MODE,
        },
        Interpreter {
            name: "miniperl",
            versioned: false,
            mode: &PERL_MODE,
        },
        Interpreter {
            name: "php",
            versioned: true,
            mode: &PHP_MODE,
        },
        Interpreter {
            name: "lua",
            versioned: true,
            mode: &LUA_MODE,
        },
        Interpreter {
            name: "luajit",
            versioned: false,
            mode: &LUA_MODE,
        },
        exact("make", &MAKEFILE_MODE),
        exact("awk", &AWK_MODE),
        exact("gawk", &AWK_MODE),
        exact("nawk", &AWK_MODE),
        exact("mawk", &AWK_MODE),
        exact("wish", &TCL_MODE),
        exact("wishx", &TCL_MODE),
        exact("tcl", &TCL_MODE),
        exact("tclsh", &TCL_MODE),
        exact("expect", &TCL_MODE),
        exact("guile", &SCHEME_MODE),
        exact("scm", &SCHEME_MODE),
        exact("clisp", &LISP_MODE),
        exact("sbcl", &LISP_MODE),
        exact("fish", &FISH_MODE),
        exact("pwsh", &POWERSHELL_MODE),
        exact("Rscript", &R_MODE),
        exact("julia", &JULIA_MODE),
        exact("elixir", &ELIXIR_MODE),
        exact("escript", &ERLANG_MODE),
        exact("groovy", &GROOVY_MODE),
        exact("crystal", &CRYSTAL_MODE),
    ],
    magic: &[
        Magic {
            prefixes: &["%YAML "],
            weak: false,
            mode: &YAML_MODE,
        },
        Magic {
            prefixes: &["---\n", "---\r\n"],
            weak: true,
            mode: &YAML_MODE,
        },
    ],
    signatures: &[
        // Emacs's `conf-mode-maybe`: XML under a configuration name is XML.
        FallbackSignature {
            after: &CONF_MODE,
            signature: Signature::XmlNotHtml,
            mode: &XML_MODE,
        },
        image(b"\x89PNG\r\n\x1a\n"),
        image(b"\xff\xd8\xff"),
        image(b"GIF87a"),
        image(b"GIF89a"),
        image(b"II*\0"),
        image(b"MM\0*"),
        FallbackSignature {
            after: &FUNDAMENTAL_MODE,
            signature: Signature::Webp,
            mode: &IMAGE_MODE,
        },
        FallbackSignature {
            after: &FUNDAMENTAL_MODE,
            signature: Signature::Prefix(b"PK\x03\x04"),
            mode: &ARCHIVE_MODE,
        },
        FallbackSignature {
            after: &FUNDAMENTAL_MODE,
            signature: Signature::Prefix(b"PK\x05\x06"),
            mode: &ARCHIVE_MODE,
        },
        FallbackSignature {
            after: &FUNDAMENTAL_MODE,
            signature: Signature::HtmlStart,
            mode: &HTML_MODE,
        },
        FallbackSignature {
            after: &FUNDAMENTAL_MODE,
            signature: Signature::XmlDeclaration,
            mode: &XML_MODE,
        },
    ],
    roles: Roles {
        fallback: Some(&FUNDAMENTAL_MODE),
        ..Roles::NONE
    },
    faces: &base_faces::FACES,
    ..ModePackage::EMPTY
};

/// The Org package: the outline, Org and Markdown modes.
pub static ORG: ModePackage = ModePackage {
    name: "core/org",
    modes: &[&OUTLINE_MODE, &ORG_MODE, &MARKDOWN_MODE],
    rules: Rules {
        extensions: &[
            (Pattern::Extension("org"), &ORG_MODE),
            (Pattern::Extension("org_archive"), &ORG_MODE),
            (Pattern::Extension("md"), &MARKDOWN_MODE),
            (Pattern::Extension("markdown"), &MARKDOWN_MODE),
        ],
        ..Rules::NONE
    },
    mime_types: &[
        ("text/x-org", &ORG_MODE),
        ("text/org", &ORG_MODE),
        ("application/x-org", &ORG_MODE),
        ("text/markdown", &MARKDOWN_MODE),
        ("text/x-markdown", &MARKDOWN_MODE),
    ],
    faces: &org_faces::FACES,
    ..ModePackage::EMPTY
};

/// The languages package: the tree-sitter languages and the JSON, TOML and
/// Emacs Lisp outlines.
pub static LANG: ModePackage = ModePackage {
    name: "core/lang",
    modes: &[
        &RUST_MODE,
        &PYTHON_MODE,
        &JS_MODE,
        &JS_MODULE_MODE,
        &TYPESCRIPT_MODE,
        &TSX_MODE,
        &GO_MODE,
        &C_MODE,
        &BASH_MODE,
        &SQL_MODE,
        &HASKELL_MODE,
        &LEAN_MODE,
        &NUSHELL_MODE,
        &LATEX_MODE,
        &JSON_MODE,
        &TOML_MODE,
        &EMACS_LISP_MODE,
    ],
    rules: Rules {
        names: &[
            (Pattern::Name("wscript"), &PYTHON_MODE),
            (Pattern::Name("SConstruct"), &PYTHON_MODE),
            (Pattern::Name("SConscript"), &PYTHON_MODE),
            (Pattern::Name(".profile"), &BASH_MODE),
            (Pattern::Name(".zprofile"), &BASH_MODE),
            (Pattern::Name(".bash_profile"), &BASH_MODE),
            (Pattern::Name(".bash_history"), &BASH_MODE),
            (Pattern::Name(".bash_login"), &BASH_MODE),
            (Pattern::Name(".bash_logout"), &BASH_MODE),
            (Pattern::Name(".login"), &BASH_MODE),
            (Pattern::Name(".zlogin"), &BASH_MODE),
            (Pattern::Name(".logout"), &BASH_MODE),
            (Pattern::Name(".zlogout"), &BASH_MODE),
            (Pattern::Name(".shrc"), &BASH_MODE),
            (Pattern::Name(".zshrc"), &BASH_MODE),
            (Pattern::Name(".kshrc"), &BASH_MODE),
            (Pattern::Name(".mkshrc"), &BASH_MODE),
            (Pattern::Name(".bashrc"), &BASH_MODE),
            (Pattern::Name(".cshrc"), &BASH_MODE),
            (Pattern::Name(".tcshrc"), &BASH_MODE),
            (Pattern::Name(".esrc"), &BASH_MODE),
            (Pattern::Name("PKGBUILD"), &BASH_MODE),
            (Pattern::Name(".emacs"), &EMACS_LISP_MODE),
            (Pattern::Name("_emacs"), &EMACS_LISP_MODE),
            (Pattern::Name(".gnus"), &EMACS_LISP_MODE),
            (Pattern::Name(".viper"), &EMACS_LISP_MODE),
            (Pattern::Name("Project.ede"), &EMACS_LISP_MODE),
        ],
        path_globs: &[(Pattern::PathGlob("/etc/profile"), &BASH_MODE)],
        extensions: &[
            (Pattern::Extension("rs"), &RUST_MODE),
            (Pattern::Extension("py"), &PYTHON_MODE),
            (Pattern::Extension("pyi"), &PYTHON_MODE),
            (Pattern::Extension("pyw"), &PYTHON_MODE),
            (Pattern::Extension("pth"), &PYTHON_MODE),
            (Pattern::Extension("js"), &JS_MODE),
            (Pattern::Extension("jsx"), &JS_MODE),
            (Pattern::Extension("cjs"), &JS_MODE),
            (Pattern::Extension("mjs"), &JS_MODULE_MODE),
            (Pattern::Extension("ts"), &TYPESCRIPT_MODE),
            (Pattern::Extension("mts"), &TYPESCRIPT_MODE),
            (Pattern::Extension("cts"), &TYPESCRIPT_MODE),
            (Pattern::Extension("tsx"), &TSX_MODE),
            (Pattern::Extension("go"), &GO_MODE),
            (Pattern::Extension("c"), &C_MODE),
            (Pattern::Extension("h"), &C_MODE),
            (Pattern::Extension("i"), &C_MODE),
            (Pattern::Extension("xs"), &C_MODE),
            (Pattern::Extension("sh"), &BASH_MODE),
            (Pattern::Extension("bash"), &BASH_MODE),
            (Pattern::Extension("zsh"), &BASH_MODE),
            (Pattern::Extension("ksh"), &BASH_MODE),
            (Pattern::Extension("csh"), &BASH_MODE),
            (Pattern::Extension("shar"), &BASH_MODE),
            (Pattern::Extension("spec"), &BASH_MODE),
            (Pattern::Extension("mspec"), &BASH_MODE),
            (Pattern::Extension("sql"), &SQL_MODE),
            (Pattern::Extension("hs"), &HASKELL_MODE),
            (Pattern::Extension("hs-boot"), &HASKELL_MODE),
            (Pattern::Extension("lean"), &LEAN_MODE),
            (Pattern::Extension("nu"), &NUSHELL_MODE),
            (Pattern::Extension("tex"), &LATEX_MODE),
            (Pattern::Extension("sty"), &LATEX_MODE),
            (Pattern::Extension("cls"), &LATEX_MODE),
            (Pattern::Extension("ltx"), &LATEX_MODE),
            (Pattern::Extension("ins"), &LATEX_MODE),
            (Pattern::Extension("dtx"), &LATEX_MODE),
            (Pattern::Extension("clo"), &LATEX_MODE),
            (Pattern::Extension("bbl"), &LATEX_MODE),
            (Pattern::Extension("json"), &JSON_MODE),
            (Pattern::Extension("jsonc"), &JSON_MODE),
            (Pattern::Extension("toml"), &TOML_MODE),
            (Pattern::Extension("el"), &EMACS_LISP_MODE),
            (Pattern::Extension("eld"), &EMACS_LISP_MODE),
            (Pattern::Extension("gyp"), &PYTHON_MODE),
            (Pattern::Extension("gypi"), &PYTHON_MODE),
            (Pattern::Extension("vpy"), &PYTHON_MODE),
            (Pattern::Extension("ipynb"), &JSON_MODE),
        ],
        ..Rules::NONE
    },
    mime_types: &[
        ("text/x-rust", &RUST_MODE),
        ("text/rust", &RUST_MODE),
        ("text/x-python", &PYTHON_MODE),
        ("text/python", &PYTHON_MODE),
        ("application/x-python", &PYTHON_MODE),
        ("text/javascript", &JS_MODE),
        ("application/javascript", &JS_MODE),
        ("text/x-javascript", &JS_MODE),
        ("text/typescript", &TYPESCRIPT_MODE),
        ("application/typescript", &TYPESCRIPT_MODE),
        ("text/x-typescript", &TYPESCRIPT_MODE),
        ("text/x-go", &GO_MODE),
        ("text/go", &GO_MODE),
        ("application/json", &JSON_MODE),
        ("text/json", &JSON_MODE),
        ("application/toml", &TOML_MODE),
        ("text/x-toml", &TOML_MODE),
        ("text/x-emacs-lisp", &EMACS_LISP_MODE),
        ("text/x-elisp", &EMACS_LISP_MODE),
        ("application/x-elisp", &EMACS_LISP_MODE),
    ],
    interpreters: &[
        Interpreter {
            name: "python",
            versioned: true,
            mode: &PYTHON_MODE,
        },
        exact("sh", &BASH_MODE),
        exact("sh5", &BASH_MODE),
        exact("bash", &BASH_MODE),
        exact("bash2", &BASH_MODE),
        exact("rbash", &BASH_MODE),
        exact("dash", &BASH_MODE),
        exact("ash", &BASH_MODE),
        exact("csh", &BASH_MODE),
        exact("jsh", &BASH_MODE),
        exact("ksh", &BASH_MODE),
        exact("wsh", &BASH_MODE),
        exact("zsh", &BASH_MODE),
        exact("mksh", &BASH_MODE),
        exact("dtksh", &BASH_MODE),
        exact("pdksh", &BASH_MODE),
        exact("wksh", &BASH_MODE),
        exact("es", &BASH_MODE),
        exact("tcsh", &BASH_MODE),
        exact("itcsh", &BASH_MODE),
        exact("oash", &BASH_MODE),
        exact("rc", &BASH_MODE),
        exact("rpm", &BASH_MODE),
        exact("node", &JS_MODE),
        exact("nodejs", &JS_MODE),
        exact("gjs", &JS_MODE),
        exact("rhino", &JS_MODE),
        exact("emacs", &EMACS_LISP_MODE),
        exact("nu", &NUSHELL_MODE),
    ],
    aliases: &[
        ("sh", &BASH_MODE),
        ("sh-mode", &BASH_MODE),
        ("shell", &BASH_MODE),
        ("shell-mode", &BASH_MODE),
    ],
    faces: &lang_faces::FACES,
    ..ModePackage::EMPTY
};

/// The directory package: the directory listing and the files launcher.
pub static DIRECTORY: ModePackage = ModePackage {
    name: "core/directory",
    modes: &[&FILES_MODE, &DIRECTORY_MODE],
    rules: Rules {
        names: &[
            (Pattern::Name(LAUNCHER_NAME), &FILES_MODE),
            (Pattern::Name("*directory*.org"), &DIRECTORY_MODE),
        ],
        ..Rules::NONE
    },
    global_bindings: &[
        ("x f", core("directory-mode")),
        ("C-x C-f", core("directory-mode")),
        ("x d", core("directory-mode")),
    ],
    roles: Roles {
        launcher: Some(&DIRECTORY_MODE),
        directory: Some(&DIRECTORY_MODE),
        ..Roles::NONE
    },
    faces: &directory_faces::FACES,
    ..ModePackage::EMPTY
};

/// The viewer's package: the buffers the viewer's session data generates.
pub static VIEWER: ModePackage = ModePackage {
    name: "core/viewer",
    modes: &[
        &LOG_MODE,
        &HELP_MODE,
        &INTERACTION_STATS_MODE,
        &INSPECTION_MODE,
    ],
    rules: Rules {
        virtual_paths: &[
            (Pattern::Path(LOG_PATH), &LOG_MODE),
            (Pattern::Path(HELP_PATH), &HELP_MODE),
            (
                Pattern::Path(INTERACTION_STATS_PATH),
                &INTERACTION_STATS_MODE,
            ),
        ],
        ..Rules::NONE
    },
    roles: Roles {
        inspection: Some(&INSPECTION_MODE),
        ..Roles::NONE
    },
    ..ModePackage::EMPTY
};

/// A generated buffer used only by the shared test catalog.
#[cfg(test)]
pub static TEST_TALLY: ModePackage = ModePackage {
    name: "test/tally",
    modes: &[&TALLY_MODE],
    rules: Rules {
        virtual_paths: &[(Pattern::Path(TALLY_PATH), &TALLY_MODE)],
        ..Rules::NONE
    },
    commands: &TALLY_COMMANDS,
    ..ModePackage::EMPTY
};

/// Native commands of the test package, which no mode names: they register
/// without changing any mode's listing.
#[cfg(test)]
static TALLY_COMMANDS: [pere_core::command_effect::NativeCommand; 3] = {
    use pere_core::command_effect::{CommandInput, Effects, NativeCommand};
    fn next_line(input: &CommandInput<'_>, effects: &mut Effects) {
        match input.text[input.byte..].find('\n') {
            Some(end) if input.byte + end + 1 < input.text.len() => {
                effects.move_point(input.byte + end + 1, false, false)
            }
            _ => effects.message("No next line", 0),
        }
    }
    fn past_end(input: &CommandInput<'_>, effects: &mut Effects) {
        effects.move_point(input.text.len() + 1, false, false);
    }
    fn nothing(_: &CommandInput<'_>, _: &mut Effects) {}
    const fn command(
        local: &'static str,
        body: pere_core::command_effect::NativeBody,
    ) -> NativeCommand {
        NativeCommand {
            namespace: &["core"],
            local,
            doc: "A test package's native command.",
            requires: &[],
            body,
        }
    }
    [
        command("tally-next-line", next_line),
        command("tally-past-end", past_end),
        command("tally-nothing", nothing),
    ]
};

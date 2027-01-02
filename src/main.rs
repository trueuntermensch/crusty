// src/main.rs - driver: parse -> codegen -> assemble+link
use crusty::backend::Target;
use crusty::codegen;
use crusty::cpp;
use crusty::parser::Parser;
use std::env;
use std::fs;
use std::path::Path;
use std::process::{exit, Command};

fn crusty_cxx_is_file(file_name: &str) -> bool {
    #[cfg(feature = "cxx")]
    {
        crusty_cxx::is_cxx_filename(file_name)
    }
    #[cfg(not(feature = "cxx"))]
    {
        file_name.ends_with(".cpp")
            || file_name.ends_with(".cc")
            || file_name.ends_with(".cxx")
            || file_name.ends_with(".C")
            || file_name.ends_with(".hpp")
            || file_name.ends_with(".hh")
            || file_name.ends_with(".hxx")
    }
}

fn main() {
    // Run on a thread with a large stack: recursive descent, codegen and
    // dropping deeply nested ASTs recurse in proportion to input nesting
    // (the parser additionally caps nesting depth; this is belt and braces).
    let child = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(run_driver);
    match child {
        Ok(h) => {
            if h.join().is_err() {
                exit(101);
            }
        }
        Err(_) => run_driver(),
    }
}

/// System include search dirs of a (cross) compiler, parsed from its
/// `-E -v` output. Empty if the compiler cannot be run.
fn cross_include_dirs(cc: &str, m32: bool) -> Vec<std::path::PathBuf> {
    let out = match Command::new(cc)
        .args(if m32 {
            vec!["-E", "-v", "-m32", "-"]
        } else {
            vec!["-E", "-v", "-"]
        })
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut dirs = Vec::new();
    let mut in_list = false;
    for line in stderr.lines() {
        if line.contains("#include <...> search starts here:") {
            in_list = true;
            continue;
        }
        if in_list {
            if line.starts_with("End of search list") {
                break;
            }
            let d = line.trim().trim_end_matches(" (framework directory)");
            if !d.is_empty() {
                dirs.push(std::path::PathBuf::from(d));
            }
        }
    }
    dirs
}

fn run_driver() {
    let mut out: Option<String> = None;
    let mut linker: Option<String> = None;
    let mut target = Target::X86_64;
    let mut target_explicit = false;
    let mut emit_asm = false;
    let mut keep_asm = false;
    let mut parse_only = false;
    let mut include_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut link_args: Vec<String> = Vec::new();
    let mut nostdlib = false;
    let mut static_link = false;
    let mut opt_level: u8 = 2;
    let mut opt_explicit = false;
    let mut inputs: Vec<String> = Vec::new();
    let mut defines: Vec<(String, String)> = Vec::new();
    let mut undefs: Vec<String> = Vec::new();
    let mut compile_only = false;
    let mut emit_cpp = false;
    let mut dep_stdout = false;
    let mut dep_write = false;
    let mut dep_file: Option<String> = None;
    let mut dep_targets: Vec<String> = Vec::new();
    let mut mm_mode = false;
    let mut shared = false;
    let mut pic = false;
    let mut pie = false;
    let mut char_unsigned_override: Option<bool> = None;
    let mut function_sections = false;
    let mut data_sections = false;
    let mut sanitize_ub = false;
    let mut coverage = false;
    let mut stack_protector: u8 = 0;
    let mut ms_anonymous_structs = false;
    let mut forced_includes: Vec<std::path::PathBuf> = Vec::new();
    let mut warned_ignored = false;
    let mut std_mode = cpp::StdMode::default_permissive();
    #[cfg(feature = "cxx")]
    let mut cxx_std_mode = crusty_cxx::CxxMode::default();
    let mut verbose = false;
    let mut dry_run = false;
    let mut save_temps = false;
    let mut sysroot: Option<std::path::PathBuf> = None;
    let mut asm_args: Vec<String> = Vec::new();
    let mut lang_override: Option<String> = None;
    let mut input_langs: Vec<(String, Option<String>)> = Vec::new();
    let mut dump_mode: Option<String> = None;
    let mut no_stdinc = false;
    let mut no_builtininc = false;
    let mut undef_all = false;
    let mut dump_macros: Option<char> = None;
    let mut imacros_files: Vec<std::path::PathBuf> = Vec::new();
    let mut no_sse = false;
    let mut no_red_zone = false;
    let mut mcmodel_kernel = false;
    let mut patchable_fn_entry: Option<(u32, u32)> = None;
    let mut lto = false;
    let mut pgo_gen: Option<String> = None;
    let mut pgo_use_path: Option<String> = None;
    let mut default_visibility: Option<String> = None;
    let mut diag_color = std::env::var_os("NO_COLOR").is_none()
        && std::io::IsTerminal::is_terminal(&std::io::stderr());
    let mut werror = false;
    let mut warn_opts = crusty::parser::WarnOpts::default();
    let mut debug_info = false;
    let mut debug_macro = false;

    let raw_args: Vec<String> = env::args().skip(1).collect();
    if raw_args.first().map(|s| s.as_str()) == Some("--ar") {
        run_builtin_ar(&raw_args[1..]);
        return;
    }
    let args = expand_response_files(raw_args);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -o requires a value");
                    exit(2);
                }
                out = Some(args[i].clone());
            }
            "-I" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -I requires a value");
                    exit(2);
                }
                include_dirs.push(std::path::PathBuf::from(args[i].clone()));
            }
            s if s.starts_with("-I") && s.len() > 2 => {
                include_dirs.push(std::path::PathBuf::from(&s[2..]));
            }
            "--linker" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: --linker requires a value");
                    exit(2);
                }
                linker = Some(args[i].clone());
            }
            "--target" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: --target requires a value");
                    exit(2);
                }
                match Target::parse(&args[i]) {
                    Some(t) => {
                        target = t;
                        target_explicit = true;
                    }
                    None => {
                        eprintln!(
                            "crusty: unknown target: {} (x86_64, aarch64, arm, i386, riscv64)",
                            args[i]
                        );
                        exit(2);
                    }
                }
            }
            "-c" => compile_only = true,
            "-static" => {
                static_link = true;
                link_args.push("-static".into());
            }
            "-shared" => shared = true,
            "-fPIC" | "-fpic" => pic = true,
            "-funsigned-char" => char_unsigned_override = Some(true),
            "-fsigned-char" => char_unsigned_override = Some(false),
            "-fPIE" | "-fpie" => {
                pic = true;
                pie = true;
            }
            "-pie" => {
                pie = true;
                link_args.push("-pie".into());
            }
            "-no-pie" => {
                pie = false;
                link_args.push("-no-pie".into());
            }
            "-E" => emit_cpp = true,
            // Dependency generation: `-M`/`-MM` print to stdout (implies -E);
            // `-MD`/`-MMD` also write a .d file next to the object.
            "-M" => dep_stdout = true,
            "-MM" => {
                dep_stdout = true;
                mm_mode = true;
            }
            "-MD" => dep_write = true,
            "-MMD" => {
                dep_write = true;
                mm_mode = true;
            }
            "-MF" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -MF requires a value");
                    exit(2);
                }
                dep_file = Some(args[i].clone());
            }
            "-MT" | "-MQ" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -MT requires a value");
                    exit(2);
                }
                dep_targets.push(args[i].clone());
            }
            s if s.starts_with("-MF") && s.len() > 3 => dep_file = Some(s[3..].to_string()),
            s if (s.starts_with("-MT") || s.starts_with("-MQ")) && s.len() > 3 => {
                dep_targets.push(s[3..].to_string());
            }
            "-x" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -x requires a value");
                    exit(2);
                }
                match args[i].as_str() {
                    "c++" => {
                        #[cfg(feature = "cxx")]
                        {
                            lang_override = Some(args[i].clone());
                        }
                        #[cfg(not(feature = "cxx"))]
                        {
                            eprintln!(
                                "crusty: C++ support is disabled (rebuild with `--features cxx`)"
                            );
                            exit(2);
                        }
                    }
                    "c" | "c-header" | "assembler" | "assembler-with-cpp" => {
                        lang_override = Some(args[i].clone());
                    }
                    "none" => lang_override = None,
                    other => {
                        eprintln!("crusty: unsupported language for -x: {}", other);
                        exit(2);
                    }
                }
            }
            s if s.starts_with("-x") && s.len() > 2 => {
                let lang = s[2..].trim_start_matches('=');
                match lang {
                    "c++" => {
                        #[cfg(feature = "cxx")]
                        {
                            lang_override = Some(lang.to_string());
                        }
                        #[cfg(not(feature = "cxx"))]
                        {
                            eprintln!(
                                "crusty: C++ support is disabled (rebuild with `--features cxx`)"
                            );
                            exit(2);
                        }
                    }
                    "c" | "c-header" | "assembler" | "assembler-with-cpp" => {
                        lang_override = Some(lang.to_string());
                    }
                    "none" => lang_override = None,
                    other => {
                        eprintln!("crusty: unsupported language for -x: {}", other);
                        exit(2);
                    }
                }
            }
            "-include" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -include requires a value");
                    exit(2);
                }
                forced_includes.push(std::path::PathBuf::from(args[i].clone()));
            }
            s if s.starts_with("-include") && s.len() > "-include".len() => {
                let f = s["-include".len()..].trim_start_matches('=');
                forced_includes.push(std::path::PathBuf::from(f));
            }
            "-imacros" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -imacros requires a value");
                    exit(2);
                }
                imacros_files.push(std::path::PathBuf::from(args[i].clone()));
            }
            s if s.starts_with("-imacros") && s.len() > "-imacros".len() => {
                let f = s["-imacros".len()..].trim_start_matches('=');
                imacros_files.push(std::path::PathBuf::from(f));
            }
            "-dM" => dump_macros = Some('M'),
            "-dD" => dump_macros = Some('D'),
            "-dN" => dump_macros = Some('N'),
            "-C" | "-CC" => {}
            "-undef" => undef_all = true,
            "-nostdinc" => no_stdinc = true,
            "-nobuiltininc" => no_builtininc = true,
            "-idirafter" | "-iquote" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: {} requires a value", args[i - 1]);
                    exit(2);
                }
                include_dirs.push(std::path::PathBuf::from(args[i].clone()));
            }
            "-pthread" => {
                add_define(&mut defines, "_REENTRANT=1");
                link_args.push("-pthread".into());
            }
            "-v" => verbose = true,
            "-###" => {
                verbose = true;
                dry_run = true;
            }
            "-save-temps" | "--save-temps" => save_temps = true,
            "-dumpmachine" => dump_mode = Some("machine".into()),
            "-dumpversion" | "-dumpfullversion" => dump_mode = Some("version".into()),
            "-print-search-dirs" => dump_mode = Some("search-dirs".into()),
            "-print-libgcc-file-name" => dump_mode = Some("libgcc".into()),
            s if s.starts_with("-print-file-name=") => {
                dump_mode = Some(format!("file:{}", &s["-print-file-name=".len()..]));
            }
            s if s.starts_with("-print-prog-name=") => {
                dump_mode = Some(format!("prog:{}", &s["-print-prog-name=".len()..]));
            }
            "--sysroot" | "-isysroot" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: {} requires a value", args[i - 1]);
                    exit(2);
                }
                sysroot = Some(std::path::PathBuf::from(&args[i]));
                link_args.push(format!("--sysroot={}", args[i]));
            }
            s if s.starts_with("--sysroot=") => {
                let p = &s["--sysroot=".len()..];
                sysroot = Some(std::path::PathBuf::from(p));
                link_args.push(s.to_string());
            }
            s if s.starts_with("-isysroot") && s.len() > "-isysroot".len() => {
                let p = s["-isysroot".len()..].trim_start_matches('=');
                sysroot = Some(std::path::PathBuf::from(p));
                link_args.push(format!("--sysroot={}", p));
            }
            s if s.starts_with("-Wl,") => {
                link_args.push(s.to_string());
                for part in s[4..].split(',') {
                    if matches!(part, "-r" | "-relocatable") {
                        compile_only = false;
                    }
                }
            }
            "-Xlinker" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -Xlinker requires a value");
                    exit(2);
                }
                link_args.push(args[i].clone());
            }
            s if s.starts_with("-Wa,") => {
                asm_args.push(s.to_string());
            }
            "-Xassembler" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -Xassembler requires a value");
                    exit(2);
                }
                asm_args.push("-Wa,".to_string() + &args[i]);
            }
            s if s.starts_with("-Wp,") => {
                let parts: Vec<&str> = s[4..].split(',').collect();
                let mut pi = 0;
                while pi < parts.len() {
                    let p = parts[pi];
                    if p == "-D" && pi + 1 < parts.len() {
                        pi += 1;
                        add_define(&mut defines, parts[pi]);
                    } else if let Some(d) = p.strip_prefix("-D") {
                        add_define(&mut defines, d);
                    } else if p == "-U" && pi + 1 < parts.len() {
                        pi += 1;
                        undefs.push(parts[pi].to_string());
                    } else if let Some(u) = p.strip_prefix("-U") {
                        undefs.push(u.to_string());
                    } else if p == "-I" && pi + 1 < parts.len() {
                        pi += 1;
                        include_dirs.push(std::path::PathBuf::from(parts[pi]));
                    } else if let Some(inc) = p.strip_prefix("-I") {
                        include_dirs.push(std::path::PathBuf::from(inc));
                    } else if p == "-MD" {
                        dep_write = true;
                        if pi + 1 < parts.len() && !parts[pi + 1].starts_with('-') {
                            pi += 1;
                            dep_file = Some(parts[pi].to_string());
                        }
                    } else if p == "-MMD" {
                        dep_write = true;
                        mm_mode = true;
                        if pi + 1 < parts.len() && !parts[pi + 1].starts_with('-') {
                            pi += 1;
                            dep_file = Some(parts[pi].to_string());
                        }
                    } else if p == "-MF" && pi + 1 < parts.len() {
                        pi += 1;
                        dep_file = Some(parts[pi].to_string());
                    } else if (p == "-MT" || p == "-MQ") && pi + 1 < parts.len() {
                        pi += 1;
                        dep_targets.push(parts[pi].to_string());
                    }
                    pi += 1;
                }
            }
            "-nostdlib" | "-nodefaultlibs" => {
                nostdlib = true;
                link_args.push(args[i].clone());
            }
            "-r" => {
                link_args.push("-no-pie".into());
                link_args.push("-Wl,-r".into());
            }
            "-T" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -T requires a linker script path");
                    exit(2);
                }
                link_args.push(format!("-Wl,-T,{}", args[i]));
            }
            s if s.starts_with("-T") && s.len() > 2 => {
                link_args.push(format!("-Wl,-T,{}", &s[2..]));
            }
            "--gc-sections" => {
                link_args.push("-Wl,--gc-sections".into());
            }
            "-D" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -D requires a value");
                    exit(2);
                }
                add_define(&mut defines, &args[i]);
            }
            "-U" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("crusty: -U requires a value");
                    exit(2);
                }
                undefs.push(args[i].clone());
            }
            s if s.starts_with("-D") && s.len() > 2 => add_define(&mut defines, &s[2..]),
            s if s.starts_with("-U") && s.len() > 2 => undefs.push(s[2..].to_string()),
            s if s.starts_with("-isystem") => {
                let dir = if s == "-isystem" {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("crusty: -isystem requires a value");
                        exit(2);
                    }
                    args[i].clone()
                } else {
                    s["-isystem".len()..].trim_start_matches('=').to_string()
                };
                include_dirs.push(std::path::PathBuf::from(dir));
            }
            // Common `cc` flags accepted so Makefiles can call crusty as a
            // drop-in compiler, but they do not change our output. Values
            // that would change semantics (`-std=banana`, `-O99`, `-m32`)
            // are rejected instead of silently ignored.
            s if s.starts_with("-O")
                || s.starts_with("-g")
                || s.starts_with("-W")
                || s.starts_with("-std=")
                || s.starts_with("-pedantic")
                || s == "-pipe"
                || s == "--coverage"
                || s.starts_with("-m")
                || s.starts_with("-f")
                || s == "-w" =>
            {
                let mut handled = false;
                if let Some(stdv) = s.strip_prefix("-std=") {
                    handled = true;
                    #[cfg(feature = "cxx")]
                    let matched_cxx = if let Some(cm) = crusty_cxx::CxxMode::from_std_name(stdv) {
                        cxx_std_mode = cm;
                        true
                    } else {
                        false
                    };
                    #[cfg(not(feature = "cxx"))]
                    let matched_cxx = false;
                    if !matched_cxx {
                        match cpp::StdMode::from_name(stdv) {
                            Some(m) => std_mode = m,
                            None => {
                                #[cfg(not(feature = "cxx"))]
                                if stdv.starts_with("c++") || stdv.starts_with("gnu++") {
                                    eprintln!("crusty: C++ support is disabled (rebuild with `--features cxx`)");
                                    exit(2);
                                }
                                eprintln!("crusty: unknown -std value: {} (supported: c89, c99, c11, c17, c23, c++11..23 and gnu* spellings)", stdv);
                                exit(2);
                            }
                        }
                    }
                }
                if let Some(v) = s.strip_prefix("-O") {
                    handled = true;
                    opt_explicit = true;
                    opt_level = match v {
                        "0" => 0,
                        "" | "1" => 1,
                        "2" => 2,
                        "3" | "fast" => 3,
                        "s" => 4,
                        "z" => 5,
                        "g" => 1,
                        _ => {
                            eprintln!("crusty: unknown optimisation level: {}", s);
                            exit(2);
                        }
                    };
                }
                if s == "-m32" || s == "-m16" {
                    handled = true;
                    if target_explicit && !matches!(target, Target::X86 | Target::X86_64) {
                        eprintln!("crusty: {} conflicts with --target={}", s, target.name());
                        exit(2);
                    }
                    target = Target::X86;
                    target_explicit = true;
                }
                if s == "-m64" {
                    handled = true;
                    if target_explicit && target != Target::X86_64 {
                        eprintln!("crusty: -m64 conflicts with --target={}", target.name());
                        exit(2);
                    }
                    target = Target::X86_64;
                    target_explicit = true;
                }
                if s == "-Werror" {
                    handled = true;
                    werror = true;
                }
                if s == "-w" || s.starts_with("-W") {
                    handled = true;
                    warn_opts.apply_flag(s);
                }
                // Kernel / freestanding machine & codegen flags
                match s {
                    "-mno-sse"
                    | "-mno-sse2"
                    | "-mno-sse3"
                    | "-mno-ssse3"
                    | "-mno-sse4"
                    | "-mno-sse4.1"
                    | "-mno-sse4.2"
                    | "-mno-mmx"
                    | "-mno-avx"
                    | "-mno-avx2"
                    | "-mno-3dnow"
                    | "-mno-fp-ret-in-387"
                    | "-mgeneral-regs-only" => {
                        handled = true;
                        no_sse = true;
                        for m in [
                            "__SSE__",
                            "__SSE2__",
                            "__SSE2_MATH__",
                            "__SSE_MATH__",
                            "__SSE3__",
                            "__SSSE3__",
                            "__SSE4_1__",
                            "__SSE4_2__",
                            "__MMX__",
                            "__AVX__",
                            "__AVX2__",
                        ] {
                            if !undefs.iter().any(|u| u == m) {
                                undefs.push(m.to_string());
                            }
                        }
                    }
                    "-mno-red-zone" => {
                        handled = true;
                        no_red_zone = true;
                    }
                    "-mred-zone" => {
                        handled = true;
                        no_red_zone = false;
                    }
                    "-mcmodel=kernel" => {
                        handled = true;
                        mcmodel_kernel = true;
                        add_define(&mut defines, "__code_model_kernel__=1");
                    }
                    _ => {}
                }
                if let Some(pfe) = s.strip_prefix("-fpatchable-function-entry=") {
                    handled = true;
                    let mut parts = pfe.split(',');
                    if let Some(Ok(n)) = parts.next().map(|x| x.parse::<u32>()) {
                        let m = parts
                            .next()
                            .and_then(|x| x.parse::<u32>().ok())
                            .unwrap_or(0);
                        patchable_fn_entry = Some((n, m));
                    }
                }
                if s == "-flto" || s.starts_with("-flto=") {
                    handled = true;
                    lto = true;
                } else if s == "-fno-lto" {
                    handled = true;
                    lto = false;
                } else if s == "-fprofile-generate" {
                    handled = true;
                    pgo_gen = Some("crusty_pgo.profraw".to_string());
                } else if let Some(p) = s.strip_prefix("-fprofile-generate=") {
                    handled = true;
                    let p = if Path::new(p).is_dir() || p.ends_with('/') {
                        format!("{}/crusty_pgo.profraw", p.trim_end_matches('/'))
                    } else {
                        p.to_string()
                    };
                    pgo_gen = Some(p);
                } else if s == "-fprofile-use" {
                    handled = true;
                    pgo_use_path = Some("crusty_pgo.profraw".to_string());
                } else if let Some(p) = s.strip_prefix("-fprofile-use=") {
                    handled = true;
                    let p = if Path::new(p).is_dir() {
                        format!("{}/crusty_pgo.profraw", p.trim_end_matches('/'))
                    } else {
                        p.to_string()
                    };
                    pgo_use_path = Some(p);
                } else if let Some(v) = s.strip_prefix("-fvisibility=") {
                    handled = true;
                    default_visibility = match v {
                        "default" => None,
                        "hidden" | "protected" | "internal" => Some(v.to_string()),
                        _ => default_visibility,
                    };
                } else if s == "-mavx2" || s == "-march=native" {
                    handled = true;
                    no_sse = false;
                }
                if let Some(cm) = s.strip_prefix("-fdiagnostics-color") {
                    handled = true;
                    diag_color = match cm {
                        "" | "=always" | "=auto" => true,
                        "=never" => false,
                        _ => diag_color,
                    };
                }
                if s.starts_with("-g") {
                    handled = true;
                    if s != "-g0" {
                        debug_info = true;
                        if s == "-g3" {
                            debug_macro = true;
                        }
                    }
                }
                if s == "-ffunction-sections" {
                    handled = true;
                    function_sections = true;
                } else if s == "-fno-function-sections" {
                    handled = true;
                    function_sections = false;
                } else if s == "-fdata-sections" {
                    handled = true;
                    data_sections = true;
                } else if s == "-fno-data-sections" {
                    handled = true;
                    data_sections = false;
                } else if s == "-fms-anonymous-structs" {
                    handled = true;
                    ms_anonymous_structs = true;
                } else if s == "-fno-ms-anonymous-structs" {
                    handled = true;
                    ms_anonymous_structs = false;
                } else if s == "-fstack-protector" || s == "-fstack-protector-strong" {
                    handled = true;
                    stack_protector = stack_protector.max(1);
                } else if s == "-fstack-protector-all" {
                    handled = true;
                    stack_protector = 2;
                } else if s.starts_with("-fno-stack-protector") {
                    handled = true;
                    stack_protector = 0;
                } else if s == "--coverage" || s == "-fprofile-arcs" || s == "-ftest-coverage" {
                    handled = true;
                    coverage = true;
                } else if s == "-fno-profile-arcs" || s == "-fno-test-coverage" {
                    handled = true;
                    coverage = false;
                } else if let Some(san) = s.strip_prefix("-fsanitize=") {
                    handled = true;
                    for part in san.split(',') {
                        match part {
                            "undefined"
                            | "signed-integer-overflow"
                            | "shift"
                            | "null"
                            | "integer-divide-by-zero" => sanitize_ub = true,
                            "address" => {
                                sanitize_ub = true;
                                link_args.push("-fsanitize=address".into());
                            }
                            _ => {}
                        }
                    }
                } else if s == "-pipe" || s.starts_with("-march=") || s.starts_with("-mtune=") {
                    handled = true;
                }
                // Known no-op kernel / Makefile flags that do not affect our codegen.
                let is_known_noop_flag = s.starts_with("-pedantic")
                    || s.starts_with("-mno-sse")
                    || s.starts_with("-mno-ssse")
                    || s.starts_with("-mno-mmx")
                    || s.starts_with("-mno-avx")
                    || s == "-msse"
                    || s == "-msse2"
                    || s == "-mmmx"
                    || s == "-mavx"
                    || s.starts_with("-mcmodel=")
                    || s.starts_with("-mpreferred-stack-boundary=")
                    || s.starts_with("-mstack-alignment=")
                    || s.starts_with("-mindirect-branch")
                    || s.starts_with("-mfunction-return=")
                    || s == "-mrecord-mcount"
                    || s == "-mfentry"
                    || s == "-mnop-mcount"
                    || s == "-msoft-float"
                    || s == "-mhard-float"
                    || s == "-mno-80387"
                    || s.starts_with("-mregparm=")
                    || s == "-mskip-rax-setup"
                    || s == "-mretpoline"
                    || s.starts_with("-mharden-sls=")
                    || s == "-mmitigate-rop"
                    || s == "-mtls-direct-seg-refs"
                    || s == "-ffreestanding"
                    || s == "-fhosted"
                    || s == "-fno-hosted"
                    || s == "-fno-delete-null-pointer-checks"
                    || s == "-fconserve-stack"
                    || s == "-fno-strict-overflow"
                    || s == "-fstrict-overflow"
                    || s == "-fno-strict-aliasing"
                    || s == "-fstrict-aliasing"
                    || s == "-fomit-frame-pointer"
                    || s == "-fno-omit-frame-pointer"
                    || s == "-fno-asynchronous-unwind-tables"
                    || s == "-fno-common"
                    || s == "-fcommon"
                    || s == "-fno-PIE"
                    || s == "-fno-pie"
                    || s == "-fno-PIC"
                    || s == "-fno-pic"
                    || s == "-fshort-wchar"
                    || s == "-fwrapv"
                    || s.starts_with("-fno-var-tracking")
                    || s == "-fno-jump-tables"
                    || s == "-fno-optimize-sibling-calls"
                    || s.starts_with("-falign-functions")
                    || s.starts_with("-falign-jumps")
                    || s.starts_with("-falign-loops")
                    || s.starts_with("-falign-labels")
                    || s.starts_with("-fmacro-prefix-map=")
                    || s.starts_with("-ffile-prefix-map=")
                    || s.starts_with("-fdebug-prefix-map=")
                    || s.starts_with("-fno-reorder-blocks")
                    || s.starts_with("-fno-ipa-")
                    || s.starts_with("-fno-tree-")
                    || s.starts_with("-fno-builtin")
                    || s.starts_with("-fbuiltin")
                    || s.starts_with("-fzero-call-used-regs=")
                    || s.starts_with("-fcf-protection")
                    || s.starts_with("-ftrivial-auto-var-init=")
                    || s == "-funsigned-char"
                    || s == "-fsigned-char"
                    || s == "-freg-struct-return"
                    || s == "-fno-allow-store-data-races"
                    || s == "-fno-stack-clash-protection"
                    || s.starts_with("-fmin-function-alignment=")
                    || s.starts_with("-fstrict-flex-arrays=")
                    || s == "-fno-stack-check"
                    || s == "-fverbose-asm";
                if !handled && !is_known_noop_flag && !warned_ignored {
                    eprintln!(
                        "crusty: warning: ignoring unsupported compiler option (first: {})",
                        s
                    );
                    warned_ignored = true;
                }
            }
            "-S" => emit_asm = true,
            "-P" => {}
            "--help" | "-h" => {
                print!("{}", usage_text());
                return;
            }
            "--version" | "-V" => {
                println!("crusty {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--keep-asm" => keep_asm = true,
            "--parse-only" => parse_only = true,
            s if s.starts_with("--target=") => match Target::parse(&s["--target=".len()..]) {
                Some(t) => {
                    target = t;
                    target_explicit = true;
                }
                None => {
                    eprintln!(
                        "crusty: unknown target: {} (x86_64, aarch64, arm, i386, riscv64)",
                        s
                    );
                    exit(2);
                }
            },
            s if s.starts_with("-l") => {
                link_args.push(s.to_string());
            }
            s if s.starts_with("-L") => {
                link_args.push(s.to_string());
            }
            s if s.starts_with('-') && s != "-" => {
                eprintln!("crusty: unknown option: {}", s);
                exit(2);
            }
            s => {
                inputs.push(s.to_string());
                input_langs.push((s.to_string(), lang_override.clone()));
            }
        }
        i += 1;
    }

    let triple = target_triple(target);
    if asm_args.iter().any(|a| a == "-Wa,--version") {
        let st = Command::new("as").arg("--version").status();
        exit(st.map(|s| s.code().unwrap_or(1)).unwrap_or(1));
    }
    if let Some(dm) = dump_mode {
        match dm.as_str() {
            "machine" => println!("{}", triple),
            "version" => println!("12.2.0"),
            "search-dirs" => {
                let mut dirs = vec!["/usr/local/lib", "/usr/lib", "/lib"];
                if let Some(sr) = &sysroot {
                    println!(
                        "install: {}/usr/lib/crusty/{}/",
                        sr.display(),
                        env!("CARGO_PKG_VERSION")
                    );
                    println!("programs: ={}/usr/bin:={}/bin", sr.display(), sr.display());
                    println!("libraries: ={}/usr/lib:={}/lib", sr.display(), sr.display());
                } else {
                    println!("install: /usr/lib/crusty/{}/", env!("CARGO_PKG_VERSION"));
                    println!("programs: =/usr/bin:/bin");
                    println!("libraries: ={}", dirs.join(":"));
                }
                let _ = &mut dirs;
            }
            "libgcc" => println!("libgcc.a"),
            s if s.starts_with("file:") => {
                let fname = &s[5..];
                let sr = sysroot.as_deref().unwrap_or_else(|| Path::new("/"));
                let cand = ["usr/lib", "lib", "usr/local/lib"]
                    .iter()
                    .map(|d| sr.join(d).join(fname))
                    .find(|p| p.exists());
                println!(
                    "{}",
                    cand.map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| fname.to_string())
                );
            }
            s if s.starts_with("prog:") => {
                let pname = &s[5..];
                println!("{}", pname);
            }
            _ => {}
        }
        return;
    }

    if verbose {
        eprintln!(
            "crusty version {} (target {})",
            env!("CARGO_PKG_VERSION"),
            triple
        );
    }
    if inputs.is_empty() {
        if verbose {
            return;
        }
        eprint!("{}", usage_text());
        exit(2);
    }
    if dry_run {
        eprintln!("crusty-cc {} {}", triple, inputs.join(" "));
        return;
    }
    // `-o` names a single output file; with `-c`/`-S` and several inputs
    // it would silently overwrite earlier outputs.
    {
        let nsrc = inputs
            .iter()
            .filter(|inp| {
                let ext = Path::new(inp)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("");
                !matches!(ext, "o" | "a" | "so")
            })
            .count();
        if out.is_some() && nsrc > 1 && (compile_only || emit_asm) {
            eprintln!("crusty: -o cannot be used with -c/-S and multiple input files");
            exit(2);
        }
    }
    let linker_bin = linker.unwrap_or_else(|| target.default_linker().into());
    let x86_m32 = target == Target::X86 && !linker_bin.contains("linux-gnu");
    // For cross targets, search the cross compiler's system include dirs
    // after the user -I dirs (but before the host's hardcoded /usr/include
    // in the preprocessor, whose glibc headers select the wrong stubs).
    if let Some(sr) = &sysroot {
        include_dirs.push(sr.join("usr/include"));
        include_dirs.push(sr.join("usr/local/include"));
    } else if target != Target::X86_64 {
        let mut cross_dirs = cross_include_dirs(&linker_bin, x86_m32);
        if cross_dirs.is_empty() {
            match target {
                Target::Aarch64 => {
                    cross_dirs.push(std::path::PathBuf::from("/usr/aarch64-linux-gnu/include"))
                }
                Target::Arm => {
                    cross_dirs.push(std::path::PathBuf::from("/usr/arm-linux-gnueabihf/include"))
                }
                Target::X86_64 => {}
                Target::X86 => {}
                Target::RiscV64 => {
                    cross_dirs.push(std::path::PathBuf::from("/usr/riscv64-linux-gnu/include"))
                }
                Target::LoongArch64 => cross_dirs.push(std::path::PathBuf::from(
                    "/usr/loongarch64-linux-gnu/include",
                )),
                Target::Ppc64 => cross_dirs.push(std::path::PathBuf::from(
                    "/usr/powerpc64le-linux-gnu/include",
                )),
            }
        }
        include_dirs.extend(cross_dirs);
    }
    let mut pp_defines = defines.clone();
    if opt_explicit && opt_level >= 1 {
        pp_defines.push(("__OPTIMIZE__".into(), "1".into()));
    }
    if shared || pic {
        pp_defines.push(("__PIC__".into(), "2".into()));
        pp_defines.push(("__pic__".into(), "2".into()));
    }
    if pie {
        pp_defines.push(("__PIE__".into(), "2".into()));
        pp_defines.push(("__pie__".into(), "2".into()));
    }
    let make_pp = || {
        let mut pp = cpp::Cpp::with_target_and_std(include_dirs.clone(), target, std_mode);
        if undef_all {
            pp.undef_all();
        }
        pp.set_no_stdinc(no_stdinc);
        pp.set_no_builtininc(no_builtininc);
        pp.set_sysroot(sysroot.clone());
        pp.set_forced_includes(forced_includes.clone());
        for (n, v) in &pp_defines {
            pp.define(n, v);
        }
        for n in &undefs {
            pp.undef(n);
        }
        if let Some(cu) = char_unsigned_override {
            if cu {
                pp.define("__CHAR_UNSIGNED__", "1");
            } else {
                pp.undef("__CHAR_UNSIGNED__");
            }
        }
        for im in &imacros_files {
            if let Ok(s) = fs::read_to_string(im) {
                let _ = pp.run(&s, Some(im.as_path()));
            }
        }
        pp
    };

    if !target.is_enabled() {
        eprintln!(
            "crusty: target '{}' is not enabled in this build (rebuild with --features {})",
            target.name(),
            target.name()
        );
        exit(2);
    }
    if shared && target != Target::X86_64 {
        eprintln!("crusty: PIC/shared libraries are not supported for the {} backend yet (absolute relocations)", target.name());
        exit(2);
    }
    // Target/PIC travel as explicit parameters (no process-global state):
    // `pic` reaches the x86-64 backend via CodeGen, the target reaches
    // the preprocessor via Cpp::with_target.

    // `-M`/`-MM`: dependency output only (implies -E, no compilation).
    // Headers are listed in discovery order; `-MM` omits system headers.
    if dep_stdout {
        let mut deps = String::new();
        for input in &inputs {
            let ext = Path::new(input)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if ext == "o" || ext == "a" || ext == "so" {
                continue;
            }
            let tgt = if !dep_targets.is_empty() {
                dep_targets.join(" ")
            } else {
                let stem = if input == "-" {
                    "a".to_string()
                } else {
                    Path::new(input)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "a".into())
                };
                format!("{}.o", stem)
            };
            let src = read_input_source(input);
            let mut pp = make_pp();
            pp.set_continue_on_error(true);
            if matches!(lang_override.as_deref(), Some("c++" | "c++-header"))
                || crusty_cxx_is_file(input)
            {
                #[cfg(feature = "cxx")]
                {
                    pp.set_cxx_mode(true);
                    pp.define("__cplusplus", cxx_std_mode.cplusplus_macro());
                }
            }
            if ext == "S" || ext == "s" {
                pp.define("__ASSEMBLER__", "1");
            }
            let path_opt = if input == "-" {
                None
            } else {
                Some(Path::new(input))
            };
            let text = match pp.run(&src, path_opt) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("crusty: preprocessor error: {}", e);
                    exit(1);
                }
            };
            if pp.had_error {
                exit(1);
            }
            let _ = text;
            let mut line = if input == "-" {
                format!("{}:", tgt)
            } else {
                format!("{}: {}", tgt, input)
            };
            for (path, sys) in pp.deps() {
                if mm_mode && *sys {
                    continue;
                }
                line.push(' ');
                line.push_str(&path.to_string_lossy());
            }
            deps.push_str(&line);
            deps.push('\n');
        }
        let target_out = dep_file.clone().or_else(|| out.clone());
        match &target_out {
            Some(o) if o != "-" => {
                if let Err(e) = fs::write(o, &deps) {
                    eprintln!("crusty: cannot write {}: {}", o, e);
                    exit(1);
                }
            }
            _ => print!("{}", deps),
        }
        return;
    }

    // `-E`: preprocess to stdout (or to `-o FILE`).
    if emit_cpp {
        let mut out_text = String::new();
        let mut had_pp_err = false;
        for input in &inputs {
            let ext = Path::new(input)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if ext == "o" || ext == "a" || ext == "so" {
                continue;
            }
            let src = read_input_source(input);
            let mut pp = make_pp();
            pp.set_continue_on_error(true);
            if matches!(lang_override.as_deref(), Some("c++" | "c++-header"))
                || crusty_cxx_is_file(input)
            {
                #[cfg(feature = "cxx")]
                {
                    pp.set_cxx_mode(true);
                    pp.define("__cplusplus", cxx_std_mode.cplusplus_macro());
                }
            }
            if ext == "S" || ext == "s" {
                pp.define("__ASSEMBLER__", "1");
            }
            let path_opt = if input == "-" {
                None
            } else {
                Some(Path::new(input))
            };
            let text = match pp.run(&src, path_opt) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("crusty: preprocessor error: {}", e);
                    exit(1);
                }
            };
            if pp.had_error {
                had_pp_err = true;
            }
            if dump_macros == Some('M') {
                out_text.push_str(&pp.dump_macros());
            } else if matches!(dump_macros, Some('D' | 'N')) {
                out_text.push_str(&pp.dump_macros());
                out_text.push_str(&text);
                if !text.ends_with('\n') {
                    out_text.push('\n');
                }
            } else {
                out_text.push_str(&text);
                if !text.ends_with('\n') {
                    out_text.push('\n');
                }
            }
        }
        match &out {
            Some(o) if o != "-" => {
                if let Err(e) = fs::write(o, &out_text) {
                    eprintln!("crusty: cannot write {}: {}", o, e);
                    exit(1);
                }
            }
            _ => print!("{}", out_text),
        }
        if had_pp_err {
            exit(1);
        }
        if dep_write {
            let dpath = dep_file.clone().or_else(|| {
                out.as_ref().map(|o| {
                    Path::new(o)
                        .with_extension("d")
                        .to_string_lossy()
                        .to_string()
                })
            });
            if let Some(dpath) = dpath {
                let tgt = if !dep_targets.is_empty() {
                    dep_targets.join(" ")
                } else {
                    out.clone().unwrap_or_default()
                };
                let first_in = inputs.first().map(|s| s.as_str()).unwrap_or("");
                let mut dtxt = if first_in == "-" {
                    format!("{}:", tgt)
                } else {
                    format!("{}: {}", tgt, first_in)
                };
                let mut pp = make_pp();
                pp.set_continue_on_error(true);
                if let Some(inp) = inputs.first() {
                    let src = read_input_source(inp);
                    let path_opt = if inp == "-" {
                        None
                    } else {
                        Some(Path::new(inp))
                    };
                    let _ = pp.run(&src, path_opt);
                }
                for (p, sys) in pp.deps() {
                    if mm_mode && *sys {
                        continue;
                    }
                    dtxt.push(' ');
                    dtxt.push_str(&p.to_string_lossy());
                }
                dtxt.push('\n');
                let _ = fs::write(&dpath, dtxt);
            }
        }
        return;
    }

    // `objects` mixes user-supplied .o/.a/.so (never deleted!) with the
    // intermediate objects we generate; only the latter are cleaned up.
    let mut objects: Vec<String> = Vec::new();
    let mut temp_objects: Vec<String> = Vec::new();
    let mut obj_dir: Option<std::path::PathBuf> = None;
    let mut wrote_any = false;

    let need_temp_dir = !compile_only
        && !parse_only
        && !emit_asm
        && input_langs.iter().any(|(inp, _)| {
            let ext = Path::new(inp)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            !matches!(ext, "o" | "a" | "so")
        });
    if need_temp_dir {
        obj_dir = Some(make_temp_dir());
    }
    let tu_obj_paths: Vec<Option<String>> = input_langs
        .iter()
        .enumerate()
        .map(|(idx, (input, _))| {
            let ext = Path::new(input)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if matches!(ext, "o" | "a" | "so") || parse_only || emit_asm {
                None
            } else if compile_only {
                let stem = if input == "-" {
                    "a".to_string()
                } else {
                    Path::new(input)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "a".into())
                };
                Some(match &out {
                    Some(o) if inputs.len() == 1 => o.clone(),
                    _ => format!("{}.o", stem),
                })
            } else {
                obj_dir.as_ref().map(|d| {
                    d.join(format!("obj{}.o", idx))
                        .to_string_lossy()
                        .to_string()
                })
            }
        })
        .collect();

    let process_tu = |idx: usize,
                      input: &str,
                      lang_opt: &Option<String>,
                      pre_obj_path: Option<&str>|
     -> bool {
        let ext = Path::new(input)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        if ext == "o" || ext == "a" || ext == "so" {
            return false;
        }
        let src = read_input_source(input);
        let is_cxx =
            matches!(lang_opt.as_deref(), Some("c++" | "c++-header")) || crusty_cxx_is_file(input);
        let is_asm = !is_cxx
            && (matches!(
                lang_opt.as_deref(),
                Some("assembler" | "assembler-with-cpp")
            ) || ext == "s"
                || ext == "S");
        let is_asm_cpp = matches!(lang_opt.as_deref(), Some("assembler-with-cpp")) || ext == "S";
        let path_opt = if input == "-" {
            None
        } else {
            Some(std::path::PathBuf::from(input))
        };

        let stem = if input == "-" {
            "a".to_string()
        } else {
            Path::new(input)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "a".into())
        };
        if save_temps && !is_asm {
            let mut pp = make_pp();
            pp.set_continue_on_error(true);
            if let Ok(t) = pp.run(&src, path_opt.as_deref()) {
                let _ = fs::write(format!("{}.i", stem), t);
            }
        }

        let (asm_text, dep_list): (String, Vec<(std::path::PathBuf, bool)>) = if is_asm {
            if is_asm_cpp {
                let mut pp = make_pp();
                pp.set_continue_on_error(true);
                pp.define("__ASSEMBLER__", "1");
                let text = match pp.run(&src, path_opt.as_deref()) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("crusty: preprocessor error: {}", e);
                        exit(1);
                    }
                };
                (text, pp.deps().to_vec())
            } else {
                (src, Vec::new())
            }
        } else {
            let mut pp = make_pp();
            pp.set_continue_on_error(true);
            if is_cxx {
                #[cfg(feature = "cxx")]
                {
                    pp.set_cxx_mode(true);
                    pp.define("__cplusplus", cxx_std_mode.cplusplus_macro());
                }
                #[cfg(not(feature = "cxx"))]
                {
                    eprintln!("crusty: C++ support is disabled (rebuild with `--features cxx`)");
                    exit(2);
                }
            }
            let mut gch_prefix = String::new();
            let mut active_forced = Vec::new();
            let gch_tag = format!("CRUSTY_GCH1:{}:{}\n", target.name(), std_mode.label());
            for fi in &forced_includes {
                let gch_path = std::path::PathBuf::from(format!("{}.gch", fi.to_string_lossy()));
                if let Ok(gch_data) = fs::read_to_string(&gch_path) {
                    if let Some(body) = gch_data.strip_prefix(&gch_tag) {
                        gch_prefix.push_str(body);
                        gch_prefix.push('\n');
                        continue;
                    }
                }
                active_forced.push(fi.clone());
            }
            pp.set_forced_includes(active_forced);
            let full_src = if gch_prefix.is_empty() {
                src
            } else {
                format!("{}\n{}", gch_prefix, src)
            };
            let pp_text = match pp.run(&full_src, path_opt.as_deref()) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("crusty: preprocessor error: {}", e);
                    exit(1);
                }
            };
            if matches!(lang_opt.as_deref(), Some("c-header" | "c++-header"))
                || ((ext == "h" || ext == "hpp")
                    && (compile_only || out.as_deref().is_some_and(|o| o.ends_with(".gch"))))
            {
                let gch_out = out.clone().unwrap_or_else(|| format!("{}.gch", input));
                let gch_payload = format!(
                    "CRUSTY_GCH1:{}:{}\n{}",
                    target.name(),
                    std_mode.label(),
                    pp_text
                );
                if let Err(e) = fs::write(&gch_out, gch_payload) {
                    eprintln!("crusty: cannot write {}: {}", gch_out, e);
                    exit(1);
                }
                eprintln!("crusty: precompiled {} -> {}", input, gch_out);
                return false;
            }
            let debug_macros: Vec<(String, String)> = if debug_macro {
                pp.dump_macros()
                    .lines()
                    .filter_map(|l| l.strip_prefix("#define "))
                    .filter_map(|rest| {
                        let mut it = rest.splitn(2, ' ');
                        let n = it.next()?.trim();
                        if n.contains('(') || n.starts_with("__") {
                            return None;
                        }
                        let v = it.next().unwrap_or("").trim();
                        Some((n.to_string(), v.to_string()))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let deps = pp.deps().to_vec();
            let fname = path_opt
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "<stdin>".into());
            let mut parser =
                match Parser::new_from_preprocessed(pp_text, fname, deps, target, std_mode) {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("crusty: lexer error: {}", e);
                        exit(1);
                    }
                };
            parser.cxx_mode = is_cxx;
            parser.ms_anonymous_structs = ms_anonymous_structs;
            parser.sanitize_ub = sanitize_ub;
            parser.stack_protector = stack_protector > 0 && !no_stdinc;
            parser.coverage = coverage;
            if let Some(cu) = char_unsigned_override {
                parser.char_unsigned = cu;
            }
            parser.opt_level = opt_level;
            match codegen::catch_panics(|| parser.parse_program()) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let tag = if diag_color {
                        "\x1b[1;31mparse error:\x1b[0m"
                    } else {
                        "parse error:"
                    };
                    eprintln!("crusty: {} {}", tag, e);
                    exit(1);
                }
                Err(msg) => {
                    let tag = if diag_color {
                        "\x1b[1;31mparse error:\x1b[0m"
                    } else {
                        "parse error:"
                    };
                    eprintln!("crusty: {} {}: {}", tag, input, msg);
                    exit(1);
                }
            }
            if warn_opts.any_enabled() {
                let warns = parser.collect_warnings_with(warn_opts);
                let wtag = if diag_color {
                    "\x1b[1;35mwarning:\x1b[0m"
                } else {
                    "warning:"
                };
                for w in &warns {
                    eprintln!("crusty: {} {}", wtag, w);
                }
                if werror && !warns.is_empty() {
                    let etag = if diag_color {
                        "\x1b[1;31merror:\x1b[0m"
                    } else {
                        "error:"
                    };
                    eprintln!("crusty: {} warnings treated as errors (-Werror)", etag);
                    exit(1);
                }
            }
            if parse_only {
                eprintln!(
                    "crusty: parse ok ({} functions, {} globals)",
                    parser.funcs.len(),
                    parser.globals.len()
                );
                return false;
            }

            let internal_default = matches!(
                target,
                Target::RiscV64
                    | Target::LoongArch64
                    | Target::Ppc64
                    | Target::Aarch64
                    | Target::X86_64
                    | Target::X86
                    | Target::Arm
            );
            let use_internal_pre = env::var_os("CRUSTY_NO_INTERNAL_AS").is_none()
                && (internal_default || env::var_os("CRUSTY_INTERNAL_AS").is_some());
            let direct_elf = !emit_asm
                && !keep_asm
                && !save_temps
                && use_internal_pre
                && matches!(
                    target,
                    Target::X86_64
                        | Target::Aarch64
                        | Target::RiscV64
                        | Target::X86
                        | Target::Arm
                        | Target::LoongArch64
                        | Target::Ppc64
                )
                && pgo_gen.is_none();
            let pgo_use = pgo_use_path
                .as_deref()
                .and_then(|p| crusty::lto_pgo::PgoProfile::load(Path::new(p)));
            let mut cg = codegen::CodeGen::gen_program_with_opts(
                &parser,
                target,
                codegen::CodeGenOpts {
                    pic: shared || pic,
                    opt_level,
                    debug_info,
                    no_sse,
                    no_red_zone,
                    mcmodel_kernel,
                    patchable_fn_entry,
                    direct_elf,
                    emit_dwarf_meta: cfg!(feature = "dwarf")
                        && debug_info
                        && !emit_asm
                        && !keep_asm
                        && !save_temps
                        && use_internal_pre,
                    lto,
                    pgo_gen: pgo_gen.clone(),
                    pgo_use,
                    tu_id: idx,
                    default_visibility: default_visibility.clone(),
                    function_sections,
                    data_sections,
                    sanitize_ub,
                    coverage,
                    stack_protector,
                    debug_macros: debug_macros.clone(),
                },
            );
            if let Some(e) = &cg.error {
                let tag = if diag_color {
                    "\x1b[1;31merror:\x1b[0m"
                } else {
                    "error:"
                };
                eprintln!("crusty: {} {}: {}", tag, input, e);
                exit(1);
            }
            if direct_elf {
                let obj_path = pre_obj_path.unwrap_or_default().to_string();
                if dep_write {
                    let dpath = dep_file.clone().unwrap_or_else(|| {
                        if compile_only {
                            Path::new(&obj_path)
                                .with_extension("d")
                                .to_string_lossy()
                                .to_string()
                        } else {
                            format!("{}.d", stem)
                        }
                    });
                    let tgt = if !dep_targets.is_empty() {
                        dep_targets.join(" ")
                    } else {
                        obj_path.clone()
                    };
                    let mut line = if input == "-" {
                        format!("{}:", tgt)
                    } else {
                        format!("{}: {}", tgt, input)
                    };
                    for (path, sys) in &parser.deps {
                        if mm_mode && *sys {
                            continue;
                        }
                        line.push(' ');
                        line.push_str(&path.to_string_lossy());
                    }
                    line.push('\n');
                    if let Err(e) = fs::write(&dpath, line) {
                        eprintln!("crusty: cannot write {}: {}", dpath, e);
                        exit(1);
                    }
                }
                match codegen::catch_panics(|| cg.finish_elf()) {
                    Ok(Ok(bytes)) => {
                        if fs::write(&obj_path, &bytes).is_err() {
                            eprintln!("crusty: cannot write {}", obj_path);
                            exit(1);
                        }
                        if compile_only {
                            eprintln!("crusty: compiled {} -> {}", input, obj_path);
                        }
                        return true;
                    }
                    Ok(Err(e)) => {
                        eprintln!(
                            "crusty: direct ELF emitter: {}, falling back to external assembler",
                            e
                        );
                    }
                    Err(msg) => {
                        eprintln!(
                            "crusty: direct ELF emitter: {}, falling back to external assembler",
                            msg
                        );
                    }
                }
                if cg.has_direct_chunks() {
                    cg = codegen::CodeGen::gen_program_with_opts(
                        &parser,
                        target,
                        codegen::CodeGenOpts {
                            pic: shared || pic,
                            opt_level,
                            debug_info,
                            no_sse,
                            no_red_zone,
                            mcmodel_kernel,
                            patchable_fn_entry,
                            direct_elf: false,
                            emit_dwarf_meta: cfg!(feature = "dwarf")
                                && debug_info
                                && !emit_asm
                                && !keep_asm
                                && !save_temps
                                && use_internal_pre,
                            lto,
                            pgo_gen: pgo_gen.clone(),
                            pgo_use: pgo_use_path
                                .as_deref()
                                .and_then(|p| crusty::lto_pgo::PgoProfile::load(Path::new(p))),
                            tu_id: idx,
                            default_visibility: default_visibility.clone(),
                            function_sections,
                            data_sections,
                            sanitize_ub,
                            coverage,
                            stack_protector,
                            debug_macros: debug_macros.clone(),
                        },
                    );
                }
            }
            (cg.finish(), parser.deps.clone())
        };

        if emit_asm {
            let asm_path = match &out {
                Some(o) if inputs.len() == 1 => o.clone(),
                _ => format!("{}.s", stem),
            };
            if fs::write(&asm_path, &asm_text).is_err() {
                eprintln!("crusty: cannot write {}", asm_path);
                exit(1);
            }
            if dep_write {
                let dpath = dep_file.clone().unwrap_or_else(|| {
                    Path::new(&asm_path)
                        .with_extension("d")
                        .to_string_lossy()
                        .to_string()
                });
                let tgt = if !dep_targets.is_empty() {
                    dep_targets.join(" ")
                } else {
                    asm_path.clone()
                };
                let mut dtxt = if input == "-" {
                    format!("{}:", tgt)
                } else {
                    format!("{}: {}", tgt, input)
                };
                for (p, sys) in &dep_list {
                    if mm_mode && *sys {
                        continue;
                    }
                    dtxt.push(' ');
                    dtxt.push_str(&p.to_string_lossy());
                }
                dtxt.push('\n');
                let _ = fs::write(&dpath, dtxt);
            }
            println!("crusty: wrote {}", asm_path);
            return true;
        }

        let obj_path = pre_obj_path.unwrap_or_default().to_string();
        // `-MD`/`-MMD`: write a make-style dependency file listing the
        // source and every header the preprocessor opened.
        if dep_write {
            let dpath = dep_file.clone().unwrap_or_else(|| {
                if compile_only {
                    Path::new(&obj_path)
                        .with_extension("d")
                        .to_string_lossy()
                        .to_string()
                } else {
                    format!("{}.d", stem)
                }
            });
            let tgt = if !dep_targets.is_empty() {
                dep_targets.join(" ")
            } else {
                obj_path.clone()
            };
            let mut line = if input == "-" {
                format!("{}:", tgt)
            } else {
                format!("{}: {}", tgt, input)
            };
            for (path, sys) in &dep_list {
                if mm_mode && *sys {
                    continue;
                }
                line.push(' ');
                line.push_str(&path.to_string_lossy());
            }
            line.push('\n');
            if let Err(e) = fs::write(&dpath, line) {
                eprintln!("crusty: cannot write {}: {}", dpath, e);
                exit(1);
            }
        }
        // Assemble with the internal assembler (enabled per-target as each
        // backend encoder lands; CRUSTY_INTERNAL_AS=1 forces all targets,
        // CRUSTY_NO_INTERNAL_AS=1 disables everywhere). Falls back to the
        // external driver on any unsupported construct (e.g. verbatim user
        // asm lines).
        let internal_default = matches!(
            target,
            Target::RiscV64
                | Target::LoongArch64
                | Target::Ppc64
                | Target::Aarch64
                | Target::X86_64
                | Target::X86
                | Target::Arm
        );
        let use_internal = env::var_os("CRUSTY_NO_INTERNAL_AS").is_none()
            && (internal_default || env::var_os("CRUSTY_INTERNAL_AS").is_some());
        let mut assembled = false;
        if use_internal {
            match codegen::catch_panics(|| crusty::asm::assemble(target, &asm_text)) {
                Ok(Ok(bytes)) => {
                    if fs::write(&obj_path, &bytes).is_ok() {
                        assembled = true;
                    }
                }
                Ok(Err(e)) => {
                    eprintln!(
                        "crusty: internal assembler: {}, using external assembler",
                        e
                    );
                }
                Err(msg) => {
                    eprintln!(
                        "crusty: internal assembler: {}, using external assembler",
                        msg
                    );
                }
            }
        }
        if keep_asm || save_temps {
            let _ = fs::write(
                format!(
                    "{}.s",
                    if save_temps {
                        stem.as_str()
                    } else {
                        obj_path.as_str()
                    }
                ),
                &asm_text,
            );
        }
        if !assembled {
            let asm_path = format!("{}.s", obj_path);
            let ext_asm: String = asm_text
                .lines()
                .filter(|l| !l.trim_start().starts_with(".crusty_dbg_"))
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            if fs::write(&asm_path, &ext_asm).is_err() {
                eprintln!("crusty: cannot write {}", asm_path);
                exit(1);
            }
            let mut cmd = Command::new(&linker_bin);
            if x86_m32 {
                cmd.arg("-m32");
            }
            for a in &asm_args {
                cmd.arg(a);
            }
            cmd.arg("-c").arg(&asm_path).arg("-o").arg(&obj_path);
            match cmd.status() {
                Ok(st) if st.success() => {}
                Ok(st) => {
                    if !keep_asm && !save_temps {
                        let _ = fs::remove_file(&asm_path);
                    }
                    eprintln!("crusty: assembler failed: {}", st);
                    exit(1);
                }
                Err(e) => {
                    if !keep_asm && !save_temps {
                        let _ = fs::remove_file(&asm_path);
                    }
                    eprintln!("crusty: cannot run assembler {}: {}", linker_bin, e);
                    exit(1);
                }
            }
            if !keep_asm && !save_temps {
                let _ = fs::remove_file(&asm_path);
            }
        }

        if compile_only {
            eprintln!("crusty: compiled {} -> {}", input, obj_path);
        }
        true
    };

    let tu_count = input_langs
        .iter()
        .filter(|(inp, _)| {
            let ext = Path::new(inp)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            !matches!(ext, "o" | "a" | "so")
        })
        .count();
    let can_parallel = tu_count > 1
        && !parse_only
        && !emit_asm
        && env::var_os("CRUSTY_NO_PARALLEL_TU").is_none()
        && input_langs.iter().all(|(inp, _)| inp != "-");

    let mut tu_wrote = vec![false; input_langs.len()];
    if can_parallel {
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(input_langs.len());
        let tu_wrote_ref: Vec<std::sync::atomic::AtomicBool> = (0..input_langs.len())
            .map(|_| std::sync::atomic::AtomicBool::new(false))
            .collect();
        std::thread::scope(|s| {
            for _ in 0..workers {
                std::thread::Builder::new()
                    .stack_size(64 << 20)
                    .spawn_scoped(s, || loop {
                        let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if idx >= input_langs.len() {
                            break;
                        }
                        let (ref input, ref lang_opt) = input_langs[idx];
                        if process_tu(idx, input, lang_opt, tu_obj_paths[idx].as_deref()) {
                            tu_wrote_ref[idx].store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    })
                    .expect("failed to spawn TU worker thread");
            }
        });
        for (i, b) in tu_wrote_ref.iter().enumerate() {
            tu_wrote[i] = b.load(std::sync::atomic::Ordering::Relaxed);
        }
    } else {
        for (idx, (input, lang_opt)) in input_langs.iter().enumerate() {
            tu_wrote[idx] = process_tu(idx, input, lang_opt, tu_obj_paths[idx].as_deref());
        }
    }

    for (idx, (input, _)) in input_langs.iter().enumerate() {
        let ext = Path::new(input)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        if ext == "o" || ext == "a" || ext == "so" {
            objects.push(input.clone());
        } else if tu_wrote[idx] {
            wrote_any = true;
            if !compile_only {
                if let Some(ref obj_path) = tu_obj_paths[idx] {
                    temp_objects.push(obj_path.clone());
                    objects.push(obj_path.clone());
                }
            }
        }
    }

    if parse_only || emit_asm {
        return;
    }

    if compile_only {
        if !wrote_any {
            exit(1);
        }
        return;
    }

    if objects.is_empty() {
        return;
    }

    if lto && !objects.is_empty() {
        let mut lto_pool: std::collections::HashMap<String, crusty::ir::IrFunc> =
            std::collections::HashMap::new();
        let mut parsed_objs: Vec<(usize, Vec<crusty::ir::IrFunc>, bool)> = Vec::new();
        for (oi, opath) in objects.iter().enumerate() {
            if let Ok(bytes) = fs::read(opath) {
                if let Some((funcs, can_replace)) =
                    crusty::lto_pgo::extract_crusty_ir_from_elf(&bytes)
                {
                    for f in &funcs {
                        if !f.is_static {
                            lto_pool.insert(f.name.clone(), f.clone());
                        }
                    }
                    parsed_objs.push((oi, funcs, can_replace));
                }
            }
        }
        if !lto_pool.is_empty() {
            // Fixed-point cross-TU inlining: up to 3 passes so chains A -> B -> C
            // across translation units inline and constant-fold with updated pool entries.
            let mut obj_changed = vec![false; parsed_objs.len()];
            for _pass in 0..3 {
                let mut pass_changed = false;
                for (pi, (_oi, funcs, can_replace)) in parsed_objs.iter_mut().enumerate() {
                    if !*can_replace {
                        continue;
                    }
                    for irf in funcs.iter_mut() {
                        if crusty::ir::inline_ir_calls(irf, &lto_pool) {
                            crusty::ir::optimize_ir(irf);
                            obj_changed[pi] = true;
                            pass_changed = true;
                            if !irf.is_static {
                                lto_pool.insert(irf.name.clone(), irf.clone());
                            }
                        }
                    }
                }
                if !pass_changed {
                    break;
                }
            }
            for (pi, (oi, funcs, can_replace)) in parsed_objs.into_iter().enumerate() {
                if !can_replace || !obj_changed[pi] {
                    continue;
                }
                if let Ok(new_obj) =
                    codegen::CodeGen::emit_lto_object(target, &funcs, shared || pic, no_sse)
                {
                    let dir = obj_dir.get_or_insert_with(make_temp_dir);
                    let lto_path = dir
                        .join(format!("lto_{}.o", oi))
                        .to_string_lossy()
                        .to_string();
                    if fs::write(&lto_path, &new_obj).is_ok() {
                        temp_objects.push(lto_path.clone());
                        objects[oi] = lto_path;
                    }
                }
            }
        }
    }

    let out_exe = out.clone().unwrap_or_else(|| {
        let stem = Path::new(&inputs[0])
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "a".into());
        if stem.is_empty() || stem == inputs[0] {
            "a.out".into()
        } else {
            format!("{}.out", stem)
        }
    });
    // Internal freestanding linker: attempted for -nostdlib builds and
    // whenever the objects define _start (no crt needed); falls back to
    // the external linker on any unsupported input.
    let gc_sections = link_args
        .iter()
        .any(|a| a == "--gc-sections" || a == "-Wl,--gc-sections");
    let has_ext_link_feat = link_args
        .iter()
        .any(|a| a == "-r" || a == "-Wl,-r" || a.starts_with("-T") || a.starts_with("-Wl,-T"));
    let try_internal = !shared
        && !has_ext_link_feat
        && env::var_os("CRUSTY_NO_INTERNAL_LINK").is_none()
        && (nostdlib || static_link || crusty::link::defines_entry(&objects));
    if try_internal {
        match crusty::link::link_gc(&objects, target, gc_sections) {
            Ok(bytes) => {
                if fs::write(&out_exe, &bytes).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&out_exe, fs::Permissions::from_mode(0o755));
                    }
                    for o in &temp_objects {
                        let _ = fs::remove_file(o);
                    }
                    if let Some(dir) = &obj_dir {
                        let _ = fs::remove_dir_all(dir);
                    }
                    if inputs.len() == 1 {
                        eprintln!("crusty: compiled {} -> {}", inputs[0], out_exe);
                    } else {
                        eprintln!("crusty: linked {} objects -> {}", objects.len(), out_exe);
                    }
                    return;
                }
                eprintln!(
                    "crusty: internal linker: cannot write {}, using external linker",
                    out_exe
                );
            }
            Err(e) => {
                eprintln!("crusty: internal linker: {}, using external linker", e);
            }
        }
    }
    let try_dyn_internal = !has_ext_link_feat
        && !static_link
        && env::var_os("CRUSTY_NO_INTERNAL_LINK").is_none()
        && (env::var_os("CRUSTY_INTERNAL_LINK").is_some() || !tool_exists(&linker_bin));
    #[cfg(not(feature = "dynlink"))]
    let _ = try_dyn_internal;
    #[cfg(feature = "dynlink")]
    if try_dyn_internal {
        match run_internal_dynamic_link(
            &objects,
            &link_args,
            sysroot.as_deref(),
            shared,
            nostdlib,
            target,
        ) {
            Ok(bytes) => {
                if fs::write(&out_exe, &bytes).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&out_exe, fs::Permissions::from_mode(0o755));
                    }
                    for o in &temp_objects {
                        let _ = fs::remove_file(o);
                    }
                    if let Some(dir) = &obj_dir {
                        let _ = fs::remove_dir_all(dir);
                    }
                    if inputs.len() == 1 {
                        eprintln!("crusty: compiled {} -> {}", inputs[0], out_exe);
                    } else {
                        eprintln!("crusty: linked {} objects -> {}", objects.len(), out_exe);
                    }
                    return;
                }
            }
            Err(e) => {
                eprintln!(
                    "crusty: internal dynamic linker: {}, using external linker",
                    e
                );
            }
        }
    }
    let mut cmd = Command::new(&linker_bin);
    for o in &objects {
        cmd.arg(o);
    }
    if shared {
        cmd.arg("-shared");
    }
    // ARM32 backend emits absolute relocations; default-PIE gcc drivers
    // reject those, so link ARM executables non-PIE.
    if matches!(target, Target::Arm | Target::X86 | Target::RiscV64)
        && !shared
        && (linker_bin.contains("gcc") || linker_bin.contains("clang") || linker_bin == "cc")
    {
        cmd.arg("-no-pie");
    }
    if x86_m32 {
        cmd.arg("-m32");
    }
    cmd.arg("-o").arg(&out_exe);
    for a in &link_args {
        cmd.arg(a);
    }
    let any_cxx = matches!(lang_override.as_deref(), Some("c++" | "c++-header"))
        || inputs.iter().any(|inp| crusty_cxx_is_file(inp));
    if any_cxx
        && !nostdlib
        && !link_args
            .iter()
            .any(|a| a == "-lstdc++" || a == "-lc++" || a == "-nodefaultlibs")
    {
        cmd.arg("-lstdc++");
    }
    let status = cmd.status();
    // Clean up only intermediates we created — never user-supplied objects.
    for o in &temp_objects {
        let _ = fs::remove_file(o);
    }
    if let Some(dir) = &obj_dir {
        let _ = fs::remove_dir_all(dir);
    }
    match status {
        Ok(s) if s.success() => {
            if inputs.len() == 1 {
                eprintln!("crusty: compiled {} -> {}", inputs[0], out_exe);
            } else {
                eprintln!("crusty: linked {} objects -> {}", objects.len(), out_exe);
            }
        }
        Ok(s) => {
            eprintln!("crusty: linker failed: {}", s);
            exit(1);
        }
        Err(e) => {
            eprintln!("crusty: cannot run linker {}: {}", linker_bin, e);
            exit(1);
        }
    }
}

fn usage_text() -> &'static str {
    "usage: crusty [options] file.c ...\n\
     options: -o FILE, -c, -S, -E, -M/-MM, -MD/-MMD [-MF FILE] [-MT TGT],\n\
     \x20        --keep-asm, --parse-only, --linker CC, --help, --version,\n\
     \x20        -I DIR, -D NAME[=VALUE], -U NAME, -L DIR, -l LIB, -include FILE,\n\
     \x20        --target x86_64|aarch64|arm|i386|riscv64\n"
}

/// Create a fresh private temp directory (no predictable names in a
/// shared /tmp) for intermediate objects of a link.
fn make_temp_dir() -> std::path::PathBuf {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0..100u128 {
        let dir = base.join(format!("crusty-{}-{}-{}", pid, nanos, attempt));
        match fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    // Fall back to the plain temp dir; object names still carry the pid.
    base
}

fn add_define(defines: &mut Vec<(String, String)>, arg: &str) {
    match arg.split_once('=') {
        Some((n, v)) => defines.push((n.to_string(), v.to_string())),
        None => defines.push((arg.to_string(), "1".to_string())),
    }
}

fn read_input_source(input: &str) -> String {
    if input == "-" {
        use std::io::Read;
        let mut s = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut s) {
            eprintln!("crusty: cannot read stdin: {}", e);
            exit(1);
        }
        s
    } else {
        match fs::read_to_string(input) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("crusty: cannot read {}: {}", input, e);
                exit(1);
            }
        }
    }
}

fn target_triple(target: Target) -> &'static str {
    match target {
        Target::X86_64 => "x86_64-linux-gnu",
        Target::Aarch64 => "aarch64-linux-gnu",
        Target::Arm => "arm-linux-gnueabihf",
        Target::X86 => "i686-linux-gnu",
        Target::RiscV64 => "riscv64-linux-gnu",
        Target::LoongArch64 => "loongarch64-linux-gnu",
        Target::Ppc64 => "powerpc64le-linux-gnu",
    }
}

fn expand_response_files(raw: Vec<String>) -> Vec<String> {
    fn expand_inner(args: Vec<String>, depth: usize, out: &mut Vec<String>) {
        if depth > 16 {
            return;
        }
        for a in args {
            if let Some(path) = a.strip_prefix('@') {
                if let Ok(content) = fs::read_to_string(path) {
                    let mut parsed = Vec::new();
                    let mut cur = String::new();
                    let mut in_sq = false;
                    let mut in_dq = false;
                    let mut esc = false;
                    for ch in content.chars() {
                        if esc {
                            cur.push(ch);
                            esc = false;
                            continue;
                        }
                        if ch == '\\' && !in_sq {
                            esc = true;
                            continue;
                        }
                        if ch == '\'' && !in_dq {
                            in_sq = !in_sq;
                            continue;
                        }
                        if ch == '"' && !in_sq {
                            in_dq = !in_dq;
                            continue;
                        }
                        if ch.is_whitespace() && !in_sq && !in_dq {
                            if !cur.is_empty() {
                                parsed.push(std::mem::take(&mut cur));
                            }
                        } else {
                            cur.push(ch);
                        }
                    }
                    if !cur.is_empty() {
                        parsed.push(cur);
                    }
                    expand_inner(parsed, depth + 1, out);
                    continue;
                }
            }
            out.push(a);
        }
    }
    let mut out = Vec::new();
    expand_inner(raw, 0, &mut out);
    out
}

fn run_builtin_ar(args: &[String]) {
    if args.len() < 2 {
        eprintln!("crusty --ar: usage: crusty --ar rcs <archive.a> <member.o>...");
        exit(2);
    }
    let _flags = &args[0];
    let archive_path = &args[1];
    let members = &args[2..];
    let mut out: Vec<u8> = b"!<arch>\n".to_vec();
    for m in members {
        let data = match fs::read(m) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("crusty --ar: cannot read {}: {}", m, e);
                exit(1);
            }
        };
        let fname = Path::new(m)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(m);
        let name_field = format!("{}/", &fname[..fname.len().min(15)]);
        let hdr = format!(
            "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
            name_field,
            0,
            0,
            0,
            "100644",
            data.len()
        );
        out.extend_from_slice(hdr.as_bytes());
        out.extend_from_slice(&data);
        if data.len() % 2 != 0 {
            out.push(b'\n');
        }
    }
    if let Err(e) = fs::write(archive_path, out) {
        eprintln!("crusty --ar: cannot write {}: {}", archive_path, e);
        exit(1);
    }
}

fn tool_exists(bin: &str) -> bool {
    let p = Path::new(bin);
    if p.components().count() > 1 {
        return p.is_file();
    }
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            if dir.join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

#[cfg(feature = "dynlink")]
fn find_lib_file(dirs: &[std::path::PathBuf], name: &str) -> Option<std::path::PathBuf> {
    for d in dirs {
        let p = d.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(feature = "dynlink")]
fn generate_crt1_object(target: Target) -> Result<Vec<u8>, String> {
    let asm = match target {
        Target::X86_64 => concat!(
            ".section .text\n",
            ".globl _start\n",
            ".type _start, @function\n",
            "_start:\n",
            "xor %ebp, %ebp\n",
            "mov %rdx, %r9\n",
            "pop %rsi\n",
            "mov %rsp, %rdx\n",
            "and $-16, %rsp\n",
            "push %rax\n",
            "push %rsp\n",
            "xor %r8d, %r8d\n",
            "xor %ecx, %ecx\n",
            "leaq main(%rip), %rdi\n",
            "call __libc_start_main@PLT\n",
            "hlt\n",
        ),
        Target::Aarch64 => concat!(
            ".section .text\n",
            ".globl _start\n",
            ".type _start, %function\n",
            "_start:\n",
            "mov x29, #0\n",
            "mov x30, #0\n",
            "mov x5, x0\n",
            "ldr x1, [sp]\n",
            "add x2, sp, #8\n",
            "mov x6, sp\n",
            "adrp x0, main\n",
            "add x0, x0, :lo12:main\n",
            "mov x3, #0\n",
            "mov x4, #0\n",
            "bl __libc_start_main\n",
            "brk #0\n",
        ),
        Target::RiscV64 => concat!(
            ".section .text\n",
            ".globl _start\n",
            ".type _start, @function\n",
            "_start:\n",
            "mv a5, a0\n",
            "ld a1, 0(sp)\n",
            "addi a2, sp, 8\n",
            "mv a6, sp\n",
            "la a0, main\n",
            "li a3, 0\n",
            "li a4, 0\n",
            "call __libc_start_main\n",
            "ebreak\n",
        ),
        Target::LoongArch64 => concat!(
            ".section .text\n",
            ".globl _start\n",
            ".type _start, @function\n",
            "_start:\n",
            "move $a5, $a0\n",
            "ld.d $a1, $sp, 0\n",
            "addi.d $a2, $sp, 8\n",
            "move $a6, $sp\n",
            "la.local $a0, main\n",
            "addi.d $a3, $zero, 0\n",
            "addi.d $a4, $zero, 0\n",
            "bl __libc_start_main\n",
            "break 0\n",
        ),
        Target::Ppc64 => concat!(
            ".section .text\n",
            ".globl _start\n",
            ".type _start, @function\n",
            "_start:\n",
            "lis 3, main@ha\n",
            "addi 3, 3, main@l\n",
            "ld 4, 0(1)\n",
            "addi 5, 1, 8\n",
            "li 6, 0\n",
            "li 7, 0\n",
            "bl __libc_start_main\n",
            "trap\n",
        ),
        Target::Arm => concat!(
            ".section .text\n",
            ".globl _start\n",
            ".type _start, %function\n",
            "_start:\n",
            "mov fp, #0\n",
            "mov lr, #0\n",
            "ldr r1, [sp]\n",
            "add r2, sp, #4\n",
            "mov r3, #0\n",
            "push {r3}\n",
            "push {r3}\n",
            "push {sp}\n",
            "movw r0, #:lower16:main\n",
            "movt r0, #:upper16:main\n",
            "bl __libc_start_main\n",
            "bkpt #0\n",
        ),
        Target::X86 => concat!(
            ".section .text\n",
            ".intel_syntax noprefix\n",
            ".globl _start\n",
            ".type _start, @function\n",
            "_start:\n",
            "xor ebp, ebp\n",
            "pop esi\n",
            "mov ecx, esp\n",
            "and esp, -16\n",
            "push eax\n",
            "push esp\n",
            "push edx\n",
            "push 0\n",
            "push 0\n",
            "push ecx\n",
            "push esi\n",
            "lea eax, [main]\n",
            "push eax\n",
            "call __libc_start_main\n",
            "hlt\n",
        ),
    };
    crusty::asm::assemble(target, asm)
}

#[cfg(feature = "dynlink")]
fn run_internal_dynamic_link(
    objects: &[String],
    link_args: &[String],
    sysroot: Option<&Path>,
    shared: bool,
    nostdlib: bool,
    target: Target,
) -> Result<Vec<u8>, String> {
    let sr = sysroot.unwrap_or_else(|| Path::new("/"));
    let mut lib_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut libs: Vec<(String, bool)> = Vec::new();
    let mut as_needed = false;
    let mut rpaths: Vec<String> = Vec::new();
    let mut soname: Option<String> = None;

    let mut flat_args: Vec<String> = Vec::with_capacity(link_args.len());
    for a in link_args {
        if let Some(rest) = a.strip_prefix("-Wl,") {
            for p in rest.split(',') {
                if !p.is_empty() {
                    flat_args.push(p.to_string());
                }
            }
        } else {
            flat_args.push(a.clone());
        }
    }
    let mut i = 0;
    while i < flat_args.len() {
        let a = &flat_args[i];
        if a == "-L" && i + 1 < flat_args.len() {
            i += 1;
            lib_dirs.push(std::path::PathBuf::from(&flat_args[i]));
        } else if let Some(d) = a.strip_prefix("-L") {
            lib_dirs.push(std::path::PathBuf::from(d));
        } else if a == "-l" && i + 1 < flat_args.len() {
            i += 1;
            libs.push((flat_args[i].clone(), as_needed));
        } else if let Some(l) = a.strip_prefix("-l") {
            libs.push((l.to_string(), as_needed));
        } else if a == "--as-needed" {
            as_needed = true;
        } else if a == "--no-as-needed" {
            as_needed = false;
        } else if a == "-soname" && i + 1 < flat_args.len() {
            i += 1;
            soname = Some(flat_args[i].clone());
        } else if let Some(s) = a.strip_prefix("-soname=") {
            soname = Some(s.to_string());
        } else if a == "-rpath" && i + 1 < flat_args.len() {
            i += 1;
            rpaths.push(flat_args[i].clone());
        } else if let Some(rp) = a.strip_prefix("-rpath=") {
            rpaths.push(rp.to_string());
        } else if a == "-pthread" {
            libs.push(("pthread".into(), as_needed));
        }
        i += 1;
    }

    let arch_subs: &[&str] = match target {
        Target::X86_64 => &[
            "usr/lib/x86_64-linux-gnu",
            "lib/x86_64-linux-gnu",
            "usr/lib64",
            "lib64",
            "usr/lib",
            "lib",
            "usr/local/lib",
        ],
        Target::Aarch64 => &[
            "usr/lib/aarch64-linux-gnu",
            "lib/aarch64-linux-gnu",
            "usr/lib64",
            "lib64",
            "usr/lib",
            "lib",
        ],
        Target::RiscV64 => &[
            "usr/lib/riscv64-linux-gnu",
            "lib/riscv64-linux-gnu",
            "usr/lib64",
            "lib64",
            "usr/lib",
            "lib",
        ],
        Target::LoongArch64 => &[
            "usr/lib/loongarch64-linux-gnu",
            "lib/loongarch64-linux-gnu",
            "usr/lib64",
            "lib64",
            "usr/lib",
            "lib",
        ],
        Target::Ppc64 => &[
            "usr/lib/powerpc64le-linux-gnu",
            "lib/powerpc64le-linux-gnu",
            "usr/lib64",
            "lib64",
            "usr/lib",
            "lib",
        ],
        Target::Arm => &[
            "usr/lib/arm-linux-gnueabihf",
            "lib/arm-linux-gnueabihf",
            "usr/lib",
            "lib",
        ],
        Target::X86 => &[
            "usr/lib/i386-linux-gnu",
            "lib/i386-linux-gnu",
            "usr/lib32",
            "lib32",
            "usr/lib",
            "lib",
        ],
    };
    for sub in arch_subs {
        let p = sr.join(sub);
        if p.is_dir() {
            lib_dirs.push(p);
        }
    }

    let mut entries: Vec<crusty::dynlink::InputEntry> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut own_crt_dir: Option<std::path::PathBuf> = None;
    if !shared && !nostdlib {
        let use_own_crt = env::var_os("CRUSTY_OWN_CRT").is_some();
        if !use_own_crt {
            if let Some(crt1) = find_lib_file(&lib_dirs, "crt1.o") {
                crusty::dynlink::expand_link_input(&crt1, &mut entries, &mut seen)?;
            } else {
                let d = make_temp_dir();
                let p = d.join("crt1.o");
                fs::write(&p, generate_crt1_object(target)?).map_err(|e| e.to_string())?;
                crusty::dynlink::expand_link_input(&p, &mut entries, &mut seen)?;
                own_crt_dir = Some(d);
            }
            if let Some(crti) = find_lib_file(&lib_dirs, "crti.o") {
                crusty::dynlink::expand_link_input(&crti, &mut entries, &mut seen)?;
            }
        } else {
            let d = make_temp_dir();
            let p = d.join("crt1.o");
            fs::write(&p, generate_crt1_object(target)?).map_err(|e| e.to_string())?;
            crusty::dynlink::expand_link_input(&p, &mut entries, &mut seen)?;
            own_crt_dir = Some(d);
        }
    }
    for o in objects {
        crusty::dynlink::expand_link_input(Path::new(o), &mut entries, &mut seen)?;
    }
    if !nostdlib && !libs.iter().any(|(l, _)| l == "c") {
        libs.push(("c".into(), false));
    }
    for (l, need_check) in &libs {
        let so_name = format!("lib{}.so", l);
        let a_name = format!("lib{}.a", l);
        if let Some(p) =
            find_lib_file(&lib_dirs, &so_name).or_else(|| find_lib_file(&lib_dirs, &a_name))
        {
            let before = entries.len();
            crusty::dynlink::expand_link_input(&p, &mut entries, &mut seen)?;
            if *need_check {
                let mut needed_syms = std::collections::HashSet::new();
                for e in &entries[..before] {
                    if let crusty::dynlink::InputEntry::ObjectOrArchive(op) = e {
                        if let Ok(b) = fs::read(op) {
                            for sname in crusty::link::collect_undef_syms(&b) {
                                needed_syms.insert(sname);
                            }
                        }
                    }
                }
                let mut used_any = false;
                for e in &entries[before..] {
                    match e {
                        crusty::dynlink::InputEntry::Shared(sl) => {
                            if sl.exports.keys().any(|k| needed_syms.contains(k)) {
                                used_any = true;
                            }
                        }
                        crusty::dynlink::InputEntry::ObjectOrArchive(_) => used_any = true,
                    }
                }
                if !used_any {
                    entries.truncate(before);
                }
            }
        }
    }
    if !shared && !nostdlib && env::var_os("CRUSTY_OWN_CRT").is_none() {
        if let Some(crtn) = find_lib_file(&lib_dirs, "crtn.o") {
            crusty::dynlink::expand_link_input(&crtn, &mut entries, &mut seen)?;
        }
    }
    let interp: Option<&str> = if shared {
        None
    } else {
        Some(match target {
            Target::X86_64 => {
                if sr.join("lib/ld-musl-x86_64.so.1").exists() {
                    "/lib/ld-musl-x86_64.so.1"
                } else {
                    "/lib64/ld-linux-x86-64.so.2"
                }
            }
            Target::Aarch64 => "/lib/ld-linux-aarch64.so.1",
            Target::RiscV64 => "/lib/ld-linux-riscv64-lp64d.so.1",
            Target::LoongArch64 => "/lib64/ld-linux-loongarch-lp64d.so.1",
            Target::Ppc64 => "/lib64/ld64.so.2",
            Target::Arm => "/lib/ld-linux-armhf.so.3",
            Target::X86 => "/lib/ld-linux.so.2",
        })
    };
    let res =
        crusty::dynlink::link_dynamic(&entries, target, shared, interp, soname.as_deref(), &rpaths);
    if let Some(d) = own_crt_dir {
        let _ = fs::remove_dir_all(d);
    }
    res
}

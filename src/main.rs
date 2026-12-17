// src/main.rs - driver: parse -> codegen -> assemble+link
use crusty::backend::Target;
use crusty::cpp;
use crusty::codegen;
use crusty::parser::Parser;
use std::env;
use std::fs;
use std::path::Path;
use std::process::{exit, Command};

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
        .args(if m32 { vec!["-E", "-v", "-m32", "-"] } else { vec!["-E", "-v", "-"] })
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
            if line.starts_with("End of search list") { break; }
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
    let mut opt_level: u8 = 2;
    let mut inputs: Vec<String> = Vec::new();
    let mut defines: Vec<(String, String)> = Vec::new();
    let mut undefs: Vec<String> = Vec::new();
    let mut compile_only = false;
    let mut emit_cpp = false;
    let mut dep_stdout = false;
    let mut dep_write = false;
    let mut dep_file: Option<String> = None;
    let mut dep_target: Option<String> = None;
    let mut mm_mode = false;
    let mut shared = false;
    let mut pic = false;
    let mut forced_includes: Vec<std::path::PathBuf> = Vec::new();
    let mut warned_ignored = false;
    let mut std_mode = cpp::StdMode::default_permissive();

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -o requires a value"); exit(2); }
                out = Some(args[i].clone());
            }
            "-I" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -I requires a value"); exit(2); }
                include_dirs.push(std::path::PathBuf::from(args[i].clone()));
            }
            s if s.starts_with("-I") && s.len() > 2 => {
                include_dirs.push(std::path::PathBuf::from(&s[2..]));
            }
            "--linker" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: --linker requires a value"); exit(2); }
                linker = Some(args[i].clone());
            }
            "--target" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: --target requires a value"); exit(2); }
                match Target::parse(&args[i]) {
                    Some(t) => { target = t; target_explicit = true; }
                    None => { eprintln!("crusty: unknown target: {} (x86_64, aarch64, arm, i386, riscv64)", args[i]); exit(2); }
                }
            }
            "-c" => compile_only = true,
            "-shared" => shared = true,
            "-fPIC" | "-fpic" => pic = true,
            "-E" => emit_cpp = true,
            // Dependency generation: `-M`/`-MM` print to stdout (implies -E);
            // `-MD`/`-MMD` also write a .d file next to the object.
            "-M" => dep_stdout = true,
            "-MM" => { dep_stdout = true; mm_mode = true; }
            "-MD" => dep_write = true,
            "-MMD" => { dep_write = true; mm_mode = true; }
            "-MF" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -MF requires a value"); exit(2); }
                dep_file = Some(args[i].clone());
            }
            "-MT" | "-MQ" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -MT requires a value"); exit(2); }
                dep_target = Some(args[i].clone());
            }
            s if s.starts_with("-MF") && s.len() > 3 => dep_file = Some(s[3..].to_string()),
            s if (s.starts_with("-MT") || s.starts_with("-MQ")) && s.len() > 3 => {
                dep_target = Some(s[3..].to_string());
            }
            "-x" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -x requires a value"); exit(2); }
                match args[i].as_str() {
                    "c" | "none" => {}
                    other => { eprintln!("crusty: unsupported language for -x: {} (only 'c' is supported)", other); exit(2); }
                }
            }
            s if s.starts_with("-x") && s.len() > 2 => {
                let lang = s[2..].trim_start_matches('=');
                match lang {
                    "c" | "none" => {}
                    other => { eprintln!("crusty: unsupported language for -x: {} (only 'c' is supported)", other); exit(2); }
                }
            }
            "-include" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -include requires a value"); exit(2); }
                forced_includes.push(std::path::PathBuf::from(args[i].clone()));
            }
            s if s.starts_with("-include") && s.len() > "-include".len() => {
                let f = s["-include".len()..].trim_start_matches('=');
                forced_includes.push(std::path::PathBuf::from(f));
            }
            "-imacros" => {
                eprintln!("crusty: -imacros is not supported (use -include instead)");
                exit(2);
            }
            "-idirafter" | "-iquote" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: {} requires a value", args[i - 1]); exit(2); }
                include_dirs.push(std::path::PathBuf::from(args[i].clone()));
            }
            "-pthread" => link_args.push("-pthread".into()),
            "-nostdlib" | "-nodefaultlibs" => {
                nostdlib = true;
                link_args.push(args[i].clone());
            }
            "-static" => link_args.push("-static".into()),
            "-D" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -D requires a value"); exit(2); }
                add_define(&mut defines, &args[i]);
            }
            "-U" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: -U requires a value"); exit(2); }
                undefs.push(args[i].clone());
            }
            s if s.starts_with("-D") && s.len() > 2 => add_define(&mut defines, &s[2..]),
            s if s.starts_with("-U") && s.len() > 2 => undefs.push(s[2..].to_string()),
            s if s.starts_with("-isystem") => {
                let dir = if s == "-isystem" {
                    i += 1;
                    if i >= args.len() { eprintln!("crusty: -isystem requires a value"); exit(2); }
                    args[i].clone()
                } else { s["-isystem".len()..].trim_start_matches('=').to_string() };
                include_dirs.push(std::path::PathBuf::from(dir));
            }
            // Common `cc` flags accepted so Makefiles can call crusty as a
            // drop-in compiler, but they do not change our output. Values
            // that would change semantics (`-std=banana`, `-O99`, `-m32`)
            // are rejected instead of silently ignored.
            s if s.starts_with("-O") || s.starts_with("-g") || s.starts_with("-W")
                || s.starts_with("-std=") || s.starts_with("-pedantic") || s == "-pipe"
                || s.starts_with("-m") || s.starts_with("-f") || s == "-w" => {
                if let Some(stdv) = s.strip_prefix("-std=") {
                    match cpp::StdMode::from_name(stdv) {
                        Some(m) => std_mode = m,
                        None => {
                            eprintln!("crusty: unknown -std value: {} (supported: c89, c99, c11, c17, c23 and gnu* spellings)", stdv);
                            exit(2);
                        }
                    }
                }
                if s.starts_with("-O") {
                    let v = &s[2..];
                    opt_level = match v {
                        "0" => 0,
                        "" | "1" => 1,
                        "2" | "3" | "4" | "s" | "z" | "g" | "fast" => 2,
                        _ => {
                            eprintln!("crusty: unknown optimisation level: {}", s);
                            exit(2);
                        }
                    };
                }
                if s == "-m32" {
                    if target_explicit && target != Target::X86 {
                        eprintln!("crusty: -m32 conflicts with --target={}", target.name());
                        exit(2);
                    }
                    target = Target::X86;
                    target_explicit = true;
                }
                if s == "-m64" {
                    if target_explicit && target != Target::X86_64 {
                        eprintln!("crusty: -m64 conflicts with --target={}", target.name());
                        exit(2);
                    }
                    target = Target::X86_64;
                    target_explicit = true;
                }
                if !s.starts_with("-std=") && !s.starts_with("-O") && !warned_ignored {
                    eprintln!("crusty: warning: ignoring unsupported compiler options (first: {}); crusty has no optimisation/debug levels yet", s);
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
            s if s.starts_with("--target=") => {
                match Target::parse(&s["--target=".len()..]) {
                    Some(t) => { target = t; target_explicit = true; }
                    None => { eprintln!("crusty: unknown target: {} (x86_64, aarch64, arm, i386, riscv64)", s); exit(2); }
                }
            }
            s if s.starts_with("-l") => { link_args.push(s.to_string()); }
            s if s.starts_with("-L") => { link_args.push(s.to_string()); }
            s if s.starts_with('-') && s != "-" => {
                eprintln!("crusty: unknown option: {}", s);
                exit(2);
            }
            s => inputs.push(s.to_string()),
        }
        i += 1;
    }

    if inputs.is_empty() {
        eprint!("{}", usage_text());
        exit(2);
    }
    // `-o` names a single output file; with `-c`/`-S` and several inputs
    // it would silently overwrite earlier outputs.
    {
        let nsrc = inputs.iter().filter(|inp| {
            let ext = Path::new(inp).extension().and_then(|e| e.to_str()).unwrap_or("");
            !matches!(ext, "o" | "a" | "so")
        }).count();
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
    if target != Target::X86_64 {
        let mut cross_dirs = cross_include_dirs(&linker_bin, x86_m32);
        if cross_dirs.is_empty() {
            match target {
                Target::Aarch64 => cross_dirs.push(std::path::PathBuf::from("/usr/aarch64-linux-gnu/include")),
                Target::Arm => cross_dirs.push(std::path::PathBuf::from("/usr/arm-linux-gnueabihf/include")),
                Target::X86_64 => {}
                Target::X86 => {}
                Target::RiscV64 => cross_dirs.push(std::path::PathBuf::from("/usr/riscv64-linux-gnu/include")),
                Target::LoongArch64 => cross_dirs.push(std::path::PathBuf::from("/usr/loongarch64-linux-gnu/include")),
            }
        }
        include_dirs.extend(cross_dirs);
    }
    if (shared || pic) && matches!(target, Target::Arm | Target::X86 | Target::RiscV64) {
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
            let ext = Path::new(input).extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext == "o" || ext == "a" || ext == "so" { continue; }
            let tgt = dep_target.clone().unwrap_or_else(|| {
                let stem = Path::new(input).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "a".into());
                format!("{}.o", stem)
            });
            let src = match fs::read_to_string(input) {
                Ok(s) => s,
                Err(e) => { eprintln!("crusty: cannot read {}: {}", input, e); exit(1); }
            };
            let mut pp = cpp::Cpp::with_target_and_std(include_dirs.clone(), target, std_mode); pp.set_forced_includes(forced_includes.clone());
            for (n, v) in &defines { pp.define(n, v); }
            for n in &undefs { pp.undef(n); }
            let text = match pp.run(&src, Some(Path::new(input))) {
                Ok(t) => t,
                Err(e) => { eprintln!("crusty: preprocessor error: {}", e); exit(1); }
            };
            let _ = text;
            let mut line = format!("{}: {}", tgt, input);
            for (path, sys) in pp.deps() {
                if mm_mode && *sys { continue; }
                line.push(' ');
                line.push_str(&path.to_string_lossy());
            }
            deps.push_str(&line);
            deps.push('\n');
        }
        let target_out = dep_file.clone().or_else(|| out.clone());
        match &target_out {
            Some(o) if o != "-" => {
                if let Err(e) = fs::write(o, &deps) { eprintln!("crusty: cannot write {}: {}", o, e); exit(1); }
            }
            _ => print!("{}", deps),
        }
        return;
    }

    // `-E`: preprocess to stdout (or to `-o FILE`).
    if emit_cpp {
        let mut out_text = String::new();
        for input in &inputs {
            let ext = Path::new(input).extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext == "o" || ext == "a" || ext == "so" { continue; }
            let src = match fs::read_to_string(input) {
                Ok(s) => s,
                Err(e) => { eprintln!("crusty: cannot read {}: {}", input, e); exit(1); }
            };
            let mut pp = cpp::Cpp::with_target_and_std(include_dirs.clone(), target, std_mode); pp.set_forced_includes(forced_includes.clone());
            for (n, v) in &defines { pp.define(n, v); }
            for n in &undefs { pp.undef(n); }
            let text = match pp.run(&src, Some(Path::new(input))) {
                Ok(t) => t,
                Err(e) => { eprintln!("crusty: preprocessor error: {}", e); exit(1); }
            };
            out_text.push_str(&text);
            if !text.ends_with('\n') { out_text.push('\n'); }
        }
        match &out {
            Some(o) if o != "-" => {
                if let Err(e) = fs::write(o, &out_text) { eprintln!("crusty: cannot write {}: {}", o, e); exit(1); }
            }
            _ => print!("{}", out_text),
        }
        return;
    }

    // `objects` mixes user-supplied .o/.a/.so (never deleted!) with the
    // intermediate objects we generate; only the latter are cleaned up.
    let mut objects: Vec<String> = Vec::new();
    let mut temp_objects: Vec<String> = Vec::new();
    let mut obj_dir: Option<std::path::PathBuf> = None;
    let mut wrote_any = false;

    for (idx, input) in inputs.iter().enumerate() {
        let ext = Path::new(input).extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext == "o" || ext == "a" || ext == "so" {
            objects.push(input.clone());
            continue;
        }
        let src = match fs::read_to_string(input) {
            Ok(s) => s,
            Err(e) => { eprintln!("crusty: cannot read {}: {}", input, e); exit(1); }
        };

        let (asm_text, dep_list): (String, Vec<(std::path::PathBuf, bool)>) = if ext == "s" || ext == "S" {
            if ext == "S" {
                let mut pp = cpp::Cpp::with_target_and_std(include_dirs.clone(), target, std_mode);
                pp.set_forced_includes(forced_includes.clone());
                for (n, v) in &defines { pp.define(n, v); }
                for n in &undefs { pp.undef(n); }
                let text = match pp.run(&src, Some(Path::new(input))) {
                    Ok(t) => t,
                    Err(e) => { eprintln!("crusty: preprocessor error: {}", e); exit(1); }
                };
                (text, pp.deps().to_vec())
            } else {
                (src, Vec::new())
            }
        } else {
            let mut parser = match Parser::new_with_options(
                src,
                Some(std::path::PathBuf::from(input)),
                include_dirs.clone(),
                defines.clone(),
                undefs.clone(),
                target,
                forced_includes.clone(),
                std_mode,
            ) {
                Ok(p) => p,
                Err(e) => { eprintln!("crusty: lexer error: {}", e); exit(1); }
            };
            parser.opt_level = opt_level;
            match codegen::catch_panics(|| parser.parse_program()) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    eprintln!("crusty: parse error: {}", e);
                    exit(1);
                }
                Err(msg) => {
                    eprintln!("crusty: parse error: {}: {}", input, msg);
                    exit(1);
                }
            }
            if parse_only {
                eprintln!("crusty: parse ok ({} functions, {} globals)", parser.funcs.len(), parser.globals.len());
                continue;
            }

            let cg = codegen::CodeGen::gen_program_opt(&parser, target, shared || pic, opt_level);
            if let Some(e) = &cg.error {
                eprintln!("crusty: error: {}: {}", input, e);
                exit(1);
            }
            (cg.finish(), parser.deps.clone())
        };

        let stem = Path::new(input).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "a".into());

        if emit_asm {
            let asm_path = match &out { Some(o) if inputs.len() == 1 => o.clone(), _ => format!("{}.s", stem) };
            if fs::write(&asm_path, &asm_text).is_err() {
                eprintln!("crusty: cannot write {}", asm_path);
                exit(1);
            }
            println!("crusty: wrote {}", asm_path);
            wrote_any = true;
            continue;
        }

        let obj_path = if compile_only {
            match &out { Some(o) if inputs.len() == 1 => o.clone(), _ => format!("{}.o", stem) }
        } else {
            let dir = obj_dir.get_or_insert_with(make_temp_dir);
            dir.join(format!("obj{}.o", idx)).to_string_lossy().to_string()
        };
        // `-MD`/`-MMD`: write a make-style dependency file listing the
        // source and every header the preprocessor opened.
        if dep_write && compile_only {
            let dpath = dep_file.clone().unwrap_or_else(|| {
                Path::new(&obj_path).with_extension("d").to_string_lossy().to_string()
            });
            let tgt = dep_target.clone().unwrap_or_else(|| obj_path.clone());
            let mut line = format!("{}: {}", tgt, input);
            for (path, sys) in &dep_list {
                if mm_mode && *sys { continue; }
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
        let internal_default = matches!(target, Target::RiscV64 | Target::LoongArch64 | Target::Aarch64 | Target::X86_64 | Target::X86 | Target::Arm);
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
                    eprintln!("crusty: internal assembler: {}, using external assembler", e);
                }
                Err(msg) => {
                    eprintln!("crusty: internal assembler: {}, using external assembler", msg);
                }
            }
        }
        if keep_asm {
            let _ = fs::write(format!("{}.s", obj_path), &asm_text);
        }
        if !assembled {
            let asm_path = format!("{}.s", obj_path);
            if fs::write(&asm_path, &asm_text).is_err() {
                eprintln!("crusty: cannot write {}", asm_path);
                exit(1);
            }
            let mut cmd = Command::new(&linker_bin);
            if x86_m32 { cmd.arg("-m32"); }
            cmd.arg("-c").arg(&asm_path).arg("-o").arg(&obj_path);
            match cmd.status() {
                Ok(st) if st.success() => {}
                Ok(st) => { if !keep_asm { let _ = fs::remove_file(&asm_path); } eprintln!("crusty: assembler failed: {}", st); exit(1); }
                Err(e) => { if !keep_asm { let _ = fs::remove_file(&asm_path); } eprintln!("crusty: cannot run assembler {}: {}", linker_bin, e); exit(1); }
            }
            if !keep_asm { let _ = fs::remove_file(&asm_path); }
        }

        if compile_only {
            eprintln!("crusty: compiled {} -> {}", input, obj_path);
            wrote_any = true;
        } else {
            temp_objects.push(obj_path.clone());
            objects.push(obj_path);
        }
    }

    if parse_only || emit_asm { return; }

    if compile_only {
        if !wrote_any { exit(1); }
        return;
    }

    let out_exe = out.clone().unwrap_or_else(|| {
        let stem = Path::new(&inputs[0]).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "a".into());
        if stem.is_empty() || stem == inputs[0] { "a.out".into() } else { format!("{}.out", stem) }
    });
    // Internal freestanding linker: attempted for -nostdlib builds and
    // whenever the objects define _start (no crt needed); falls back to
    // the external linker on any unsupported input.
    let try_internal = !shared
        && env::var_os("CRUSTY_NO_INTERNAL_LINK").is_none()
        && (nostdlib
            || env::var_os("CRUSTY_INTERNAL_LINK").is_some()
            || crusty::link::defines_entry(&objects));
    if try_internal {
        match crusty::link::link(&objects, target) {
            Ok(bytes) => {
                if fs::write(&out_exe, &bytes).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&out_exe, fs::Permissions::from_mode(0o755));
                    }
                    for o in &temp_objects { let _ = fs::remove_file(o); }
                    if let Some(dir) = &obj_dir { let _ = fs::remove_dir_all(dir); }
                    if inputs.len() == 1 { eprintln!("crusty: compiled {} -> {}", inputs[0], out_exe); }
                    else { eprintln!("crusty: linked {} objects -> {}", objects.len(), out_exe); }
                    return;
                }
                eprintln!("crusty: internal linker: cannot write {}, using external linker", out_exe);
            }
            Err(e) => {
                eprintln!("crusty: internal linker: {}, using external linker", e);
            }
        }
    }
    let mut cmd = Command::new(&linker_bin);
    for o in &objects { cmd.arg(o); }
    if shared { cmd.arg("-shared"); }
    // ARM32 backend emits absolute relocations; default-PIE gcc drivers
    // reject those, so link ARM executables non-PIE.
    if matches!(target, Target::Arm | Target::X86 | Target::RiscV64) && !shared
        && (linker_bin.contains("gcc") || linker_bin.contains("clang") || linker_bin == "cc") {
        cmd.arg("-no-pie");
    }
    if x86_m32 { cmd.arg("-m32"); }
    cmd.arg("-o").arg(&out_exe);
    for a in &link_args { cmd.arg(a); }
    let status = cmd.status();
    // Clean up only intermediates we created — never user-supplied objects.
    for o in &temp_objects { let _ = fs::remove_file(o); }
    if let Some(dir) = &obj_dir { let _ = fs::remove_dir_all(dir); }
    match status {
        Ok(s) if s.success() => {
            if inputs.len() == 1 { eprintln!("crusty: compiled {} -> {}", inputs[0], out_exe); }
            else { eprintln!("crusty: linked {} objects -> {}", objects.len(), out_exe); }
        }
        Ok(s) => { eprintln!("crusty: linker failed: {}", s); exit(1); }
        Err(e) => { eprintln!("crusty: cannot run linker {}: {}", linker_bin, e); exit(1); }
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

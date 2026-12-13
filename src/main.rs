// src/main.rs - driver: parse -> codegen -> assemble+link
mod ast;
mod backend;
mod codegen;
mod lexer;
mod parser;
mod preproc;
mod cpp;

use backend::Target;
use parser::Parser;
use std::env;
use std::fs;
use std::path::Path;
use std::process::{exit, Command};

fn main() {
    let mut out: Option<String> = None;
    let mut linker: Option<String> = None;
    let mut target = Target::X86_64;
    let mut emit_asm = false;
    let mut keep_asm = false;
    let mut parse_only = false;
    let mut include_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut link_args: Vec<String> = Vec::new();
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
                    Some(t) => target = t,
                    None => { eprintln!("crusty: unknown target: {} (x86_64, aarch64, arm)", args[i]); exit(2); }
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
            }
            "-include" | "-imacros" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: {} requires a value", args[i - 1]); exit(2); }
            }
            "-idirafter" | "-iquote" => {
                i += 1;
                if i >= args.len() { eprintln!("crusty: {} requires a value", args[i - 1]); exit(2); }
                include_dirs.push(std::path::PathBuf::from(args[i].clone()));
            }
            "-pthread" => link_args.push("-pthread".into()),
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
            // Common `cc` flags that do not change our output; accepted so
            // Makefiles can call crusty as a drop-in compiler. Any `-f*`
            // (optimisation/codegen), `-m*` (machine), `-W*` (warnings),
            // `-O*`/`-g*` and `-std=*` is ignored rather than rejected.
            s if s.starts_with("-O") || s.starts_with("-g") || s.starts_with("-W")
                || s.starts_with("-std=") || s.starts_with("-pedantic") || s == "-pipe"
                || s.starts_with("-m") || s.starts_with("-f") || s == "-w" => {}
            "-S" => emit_asm = true,
            "-P" => {}
            "--keep-asm" => keep_asm = true,
            "--parse-only" => parse_only = true,
            s if s.starts_with("--target=") => {
                match Target::parse(&s["--target=".len()..]) {
                    Some(t) => target = t,
                    None => { eprintln!("crusty: unknown target: {} (x86_64, aarch64, arm)", s); exit(2); }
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
        eprintln!("usage: crusty [options] file.c ...");
        eprintln!("options: -o FILE, -c, -S, -E, -M/-MM, -MD/-MMD [-MF FILE] [-MT TGT],");
        eprintln!("         --keep-asm, --parse-only, --linker CC,");
        eprintln!("         -I DIR, -D NAME[=VALUE], -U NAME, -L DIR, -l LIB,");
        eprintln!("         --target x86_64|aarch64|arm");
        exit(2);
    }
    let linker_bin = linker.unwrap_or_else(|| target.default_linker().into());
    let (lsz, arch) = match target { Target::Arm => (4usize, 2usize), Target::Aarch64 => (8, 1), _ => (8, 0) };
    if shared || pic {
        backend::PIC.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    cpp::LONG_SIZE.store(lsz, std::sync::atomic::Ordering::Relaxed);
    cpp::ARCH.store(arch, std::sync::atomic::Ordering::Relaxed);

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
            let mut pp = cpp::Cpp::new(include_dirs.clone());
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
            let mut pp = cpp::Cpp::new(include_dirs.clone());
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

    let mut objects: Vec<String> = Vec::new();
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

        let mut parser = match Parser::new_with_options(
            src,
            Some(std::path::PathBuf::from(input)),
            include_dirs.clone(),
            defines.clone(),
            undefs.clone(),
        ) {
            Ok(p) => p,
            Err(e) => { eprintln!("crusty: lexer error: {}", e); exit(1); }
        };
        if target == Target::Arm { parser.long_size = 4; }
        if let Err(e) = parser.parse_program() {
            eprintln!("crusty: parse error: {}", e);
            exit(1);
        }
        if parse_only {
            eprintln!("crusty: parse ok ({} functions, {} globals)", parser.funcs.len(), parser.globals.len());
            continue;
        }

        let cg = codegen::CodeGen::gen_program(&parser, target);
        let asm_text = cg.finish();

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
            std::env::temp_dir().join(format!("crusty-{}-{}.o", std::process::id(), idx)).to_string_lossy().to_string()
        };
        // `-MD`/`-MMD`: write a make-style dependency file listing the
        // source and every header the preprocessor opened.
        if dep_write && compile_only {
            let dpath = dep_file.clone().unwrap_or_else(|| {
                Path::new(&obj_path).with_extension("d").to_string_lossy().to_string()
            });
            let tgt = dep_target.clone().unwrap_or_else(|| obj_path.clone());
            let mut line = format!("{}: {}", tgt, input);
            for (path, sys) in &parser.deps {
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
        let asm_path = format!("{}.s", obj_path);
        if fs::write(&asm_path, &asm_text).is_err() {
            eprintln!("crusty: cannot write {}", asm_path);
            exit(1);
        }
        let mut cmd = Command::new(&linker_bin);
        cmd.arg("-c").arg(&asm_path).arg("-o").arg(&obj_path);
        match cmd.status() {
            Ok(st) if st.success() => {}
            Ok(st) => { if !keep_asm { let _ = fs::remove_file(&asm_path); } eprintln!("crusty: assembler failed: {}", st); exit(1); }
            Err(e) => { if !keep_asm { let _ = fs::remove_file(&asm_path); } eprintln!("crusty: cannot run assembler {}: {}", linker_bin, e); exit(1); }
        }
        if !keep_asm { let _ = fs::remove_file(&asm_path); }

        if compile_only {
            eprintln!("crusty: compiled {} -> {}", input, obj_path);
            wrote_any = true;
        } else {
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
    let mut cmd = Command::new(&linker_bin);
    for o in &objects { cmd.arg(o); }
    if shared { cmd.arg("-shared"); }
    cmd.arg("-o").arg(&out_exe);
    for a in &link_args { cmd.arg(a); }
    let status = cmd.status();
    for o in &objects { let _ = fs::remove_file(o); }
    match status {
        Ok(s) if s.success() => {
            if inputs.len() == 1 { eprintln!("crusty: compiled {} -> {}", inputs[0], out_exe); }
            else { eprintln!("crusty: linked {} objects -> {}", objects.len(), out_exe); }
        }
        Ok(s) => { eprintln!("crusty: linker failed: {}", s); exit(1); }
        Err(e) => { eprintln!("crusty: cannot run linker {}: {}", linker_bin, e); exit(1); }
    }
}

fn add_define(defines: &mut Vec<(String, String)>, arg: &str) {
    match arg.split_once('=') {
        Some((n, v)) => defines.push((n.to_string(), v.to_string())),
        None => defines.push((arg.to_string(), "1".to_string())),
    }
}

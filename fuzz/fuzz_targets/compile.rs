#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(src) = std::str::from_utf8(data) {
        let mut pp = crusty::cpp::Cpp::with_target(Vec::new(), crusty::backend::Target::X86_64);
        if let Ok(pp_text) = pp.run(src, None) {
            if let Ok(mut parser) = crusty::parser::Parser::new_from_preprocessed(
                pp_text,
                "<fuzz>".to_string(),
                Vec::new(),
                crusty::backend::Target::X86_64,
                crusty::cpp::StdMode::default_permissive(),
            ) {
                if parser.parse_program().is_ok() {
                    let _ = crusty::codegen::CodeGen::gen_program(&parser, crusty::backend::Target::X86_64);
                }
            }
        }
    }
});

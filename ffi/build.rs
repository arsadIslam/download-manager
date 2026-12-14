use std::fmt::Write as _;

fn c_type(ty: &str, records: &[(&str, &str)]) -> String {
    if let Some(pointer) = ty.strip_prefix('*') {
        let pointer = pointer.trim_start();
        if let Some(pointee) = pointer.strip_prefix("const ") {
            return format!("const {} *", c_type(pointee, records));
        }
        return format!(
            "{} *",
            c_type(pointer.strip_prefix("mut ").expect("ABI pointer"), records)
        );
    }
    match ty {
        "u8" => "uint8_t",
        "u32" => "uint32_t",
        "u64" => "uint64_t",
        "i64" => "int64_t",
        "f64" => "double",
        name => {
            records
                .iter()
                .find(|(rust, _)| *rust == name)
                .expect("ABI type")
                .1
        }
    }
    .into()
}

fn field(out: &mut String, name: &str, ty: &str, records: &[(&str, &str)]) {
    if let Some(array) = ty.strip_prefix('[').and_then(|ty| ty.strip_suffix(']')) {
        let (base, length) = array.split_once(';').expect("ABI array");
        writeln!(
            out,
            "    {} {name}[{}];",
            c_type(base.trim(), records),
            length.trim()
        )
        .unwrap();
    } else {
        writeln!(out, "    {} {name};", c_type(ty, records)).unwrap();
    }
}

macro_rules! abi {
    (
        constants { $($constant:ident = $value:literal;)* }
        records { $($rust:ident => $c:ident { $($field:ident: $field_ty:ty,)* })* }
        functions { $($entry:ident($($arg:ident: $arg_ty:ty),*) = $impl:ident;)* }
    ) => {
        fn render() -> String {
            let mut out = String::from(
                "/* Generated from ffi/abi/v1.rs. See docs/ffi.md for the calling contract. */\n\
                #ifndef DOWNLOAD_MANAGER_V1_H\n#define DOWNLOAD_MANAGER_V1_H\n\n#include <stdint.h>\n\n\
                #ifdef __cplusplus\nextern \"C\" {\n#endif\n\n"
            );
            let names = [$( (stringify!($rust), stringify!($c)), )*];
            $(writeln!(out, "#define {} {}", stringify!($constant), stringify!($value)).unwrap();)*
            $(writeln!(out, "\ntypedef struct {} {{", stringify!($c)).unwrap();
              $(field(&mut out, stringify!($field), stringify!($field_ty), &names);)*
              writeln!(out, "}} {};", stringify!($c)).unwrap();)*
            out.push('\n');
            $(
                let args: Vec<String> = vec![$(format!("{} {}", c_type(stringify!($arg_ty), &names), stringify!($arg))),*];
                let args = if args.is_empty() { "void".to_owned() } else { args.join(", ") };
                writeln!(out, "uint32_t {}({args});", stringify!($entry)).unwrap();
            )*
            out.push_str("\n#ifdef __cplusplus\n}\n#endif\n\n#endif\n");
            out
        }
    };
}

include!("abi/v1.rs");

fn main() {
    let expected = render();
    if std::env::args().any(|arg| arg == "--emit-header") {
        print!("{expected}");
    } else {
        println!("cargo:rerun-if-changed=abi/v1.rs");
        println!("cargo:rerun-if-changed=include/download_manager_v1.h");
        assert_eq!(
            std::fs::read_to_string("include/download_manager_v1.h")
                .as_deref()
                .ok(),
            Some(expected.as_str()),
            "checked-in C header is out of date. See docs/ffi.md for regeneration."
        );
    }
}

//! Optional C++ frontend support crate for `crusty`.
//! Enable with `--features cxx` (included in default features).

/// Returns `true` if `file_name` has a C++ source or header extension.
pub fn is_cxx_filename(file_name: &str) -> bool {
    file_name.ends_with(".cpp")
        || file_name.ends_with(".cc")
        || file_name.ends_with(".cxx")
        || file_name.ends_with(".C")
        || file_name.ends_with(".hpp")
        || file_name.ends_with(".hh")
        || file_name.ends_with(".hxx")
}

/// Returns `true` if `-x <lang>` selects a C++ language mode.
pub fn is_cxx_lang_flag(lang: &str) -> bool {
    matches!(lang, "c++" | "c++-header")
}

/// C++ standard mode and configuration for future/basic C++ support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CxxMode {
    pub std_year: u32,
}

impl Default for CxxMode {
    fn default() -> Self {
        Self { std_year: 2017 }
    }
}

impl CxxMode {
    pub fn from_std_name(name: &str) -> Option<Self> {
        match name {
            "c++98" | "gnu++98" | "c++03" | "gnu++03" => Some(Self { std_year: 1997 }),
            "c++11" | "gnu++11" => Some(Self { std_year: 2011 }),
            "c++14" | "gnu++14" => Some(Self { std_year: 2014 }),
            "c++17" | "gnu++17" => Some(Self { std_year: 2017 }),
            "c++20" | "gnu++20" => Some(Self { std_year: 2020 }),
            "c++23" | "gnu++23" => Some(Self { std_year: 2023 }),
            _ => None,
        }
    }

    /// `__cplusplus` macro value for the selected C++ standard.
    pub fn cplusplus_macro(self) -> &'static str {
        match self.std_year {
            1997 => "199711L",
            2011 => "201103L",
            2014 => "201402L",
            2017 => "201703L",
            2020 => "202002L",
            2023 => "202302L",
            _ => "201703L",
        }
    }
}

/// Map standard C++ `<c*>` wrapper headers to their C standard library equivalents.
pub fn map_cxx_std_header(name: &str) -> Option<&'static str> {
    match name {
        "cassert" => Some("assert.h"),
        "cctype" => Some("ctype.h"),
        "cerrno" => Some("errno.h"),
        "cfloat" => Some("float.h"),
        "cinttypes" => Some("inttypes.h"),
        "climits" => Some("limits.h"),
        "clocale" => Some("locale.h"),
        "cmath" => Some("math.h"),
        "csetjmp" => Some("setjmp.h"),
        "csignal" => Some("signal.h"),
        "cstdarg" => Some("stdarg.h"),
        "cstdbool" => Some("stdbool.h"),
        "cstddef" => Some("stddef.h"),
        "cstdint" => Some("stdint.h"),
        "cstdio" => Some("stdio.h"),
        "cstdlib" => Some("stdlib.h"),
        "cstring" => Some("string.h"),
        "ctime" => Some("time.h"),
        "cwchar" => Some("wchar.h"),
        "cwctype" => Some("wctype.h"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cxx_extensions_and_modes() {
        assert!(is_cxx_filename("foo.cpp"));
        assert!(is_cxx_filename("bar.cc"));
        assert!(is_cxx_filename("baz.cxx"));
        assert!(!is_cxx_filename("main.c"));
        assert!(is_cxx_lang_flag("c++"));
        let m20 = CxxMode::from_std_name("c++20").unwrap();
        assert_eq!(m20.cplusplus_macro(), "202002L");
        assert_eq!(map_cxx_std_header("cstdio"), Some("stdio.h"));
        assert_eq!(map_cxx_std_header("vector"), None);
    }
}

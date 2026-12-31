//! Share the six fixed completion strings without linking GPUI or the
//! entire desktop interface into either phone. Reject dynamic messages.
use fluent_syntax::ast::{Entry, Pattern, PatternElement};
use std::{env, fmt::Write, fs, path::PathBuf};

fn main() {
    let mut lookup = String::from(
        "fn oauth_completion_text(locale: &str, key: &str) -> &'static str { match (locale, key) {\n",
    );
    for locale in ["en", "de", "es", "ko"] {
        let path = format!("../../app/locales/{locale}/app.ftl");
        println!("cargo:rerun-if-changed={path}");
        let text = fs::read_to_string(&path).expect("Read Work catalog");
        let catalog = fluent_syntax::parser::parse(text.as_str())
            .unwrap_or_else(|_| panic!("Invalid Fluent catalog {path}"));
        for suffix in [
            "signed-in",
            "close",
            "signed-in-maple",
            "not-saved",
            "failed",
            "retry",
        ] {
            let key = format!("flows-oauth-{suffix}");
            let mut matches = catalog.body.iter().filter_map(|entry| match entry {
                Entry::Message(message) if message.id.name == key => Some(message),
                _ => None,
            });
            let Some(Some(Pattern { elements })) = matches.next().map(|message| &message.value)
            else {
                panic!("Missing {key} in {path}");
            };
            let [PatternElement::TextElement { value }] = elements.as_slice() else {
                panic!("Browser text must be a literal in {path} ({key})");
            };
            assert!(matches.next().is_none(), "Duplicate {key} in {path}");
            writeln!(lookup, "({locale:?}, {key:?}) => {value:?},").unwrap();
        }
    }
    lookup.push_str("_ => unreachable!(\"fixed locale and completion key\"), } }");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("browser-text.rs"), lookup).unwrap();
}

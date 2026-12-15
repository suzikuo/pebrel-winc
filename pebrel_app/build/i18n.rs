use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

#[path = "i18n/catalog.rs"]
mod catalog;

pub fn generate(directory: &Path, output: &Path) -> Result<(), String> {
    let path = directory.join("zh-CN.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let source = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let chinese = catalog::parse(&source)?;
    if chinese.is_empty() {
        return Err("empty zh-CN catalog".into());
    }
    for message in chinese.values() {
        catalog::placeholders(message)?;
    }
    let mut variants = BTreeSet::new();
    let keys = chinese.keys().collect::<Vec<_>>();
    let mut code = String::new();
    code.push_str(
        "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n#[repr(usize)]\npub enum Message {\n",
    );
    for key in &keys {
        let variant = message_variant(key)?;
        if !variants.insert(variant.clone()) {
            return Err(format!("message variant collision: {key}"));
        }
        writeln!(code, "{variant},").unwrap();
    }
    code.push_str("}\nfn message_id(key: &str) -> Option<Message> { match key {\n");
    for key in &keys {
        writeln!(code, "{key:?} => Some(Message::{}),", message_variant(key)?).unwrap();
    }
    code.push_str("_ => None,\n}}\n");
    // A const array can be materialized on the caller's stack in debug builds.
    writeln!(code, "static MESSAGES: [&str; {}] = [", keys.len()).unwrap();
    for message in chinese.values() {
        writeln!(code, "{message:?},").unwrap();
    }
    code.push_str("];\n");
    std::fs::write(output, code).map_err(|error| error.to_string())
}

fn message_variant(key: &str) -> Result<String, String> {
    let mut variant = String::new();
    for part in key.split(['.', '_', '-']) {
        let mut letters = part.chars();
        let first = letters.next().ok_or_else(|| format!("empty id segment: {key}"))?;
        if !first.is_ascii_alphabetic()
            || !letters.clone().all(|letter| letter.is_ascii_alphanumeric())
        {
            return Err(format!("invalid message id: {key}"));
        }
        variant.push(first.to_ascii_uppercase());
        variant.extend(letters);
    }
    Ok(variant)
}

#[cfg(test)]
mod tests {
    use super::catalog;

    #[test]
    fn rejects_duplicate_empty_and_nonstring_messages() {
        for source in
            [r#"{"a":"A","a":"B"}"#, r#"{"a.b":"A","a":{"b":"B"}}"#, r#"{"a":null}"#, r#"{"a":""}"#]
        {
            assert!(catalog::parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn placeholders_support_unicode_text_repetitions_and_escaped_braces() {
        let names = catalog::placeholders("你好 {name}: {{code}} {name} {count}").unwrap();
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["count", "name"]);
        assert!(catalog::placeholders("broken {name").is_err());
        assert!(catalog::placeholders("broken }").is_err());
    }
}

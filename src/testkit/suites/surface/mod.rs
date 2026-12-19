mod app;
mod handle;
mod open;
mod overseer;
mod readable;

/// The paths `source` names in kerros that aren't items at its root, its prelude or Overseer, which an app reaches only
/// through `kerros::overseer`
fn beyond_the_root(source: &str) -> Vec<String> {
    let mut beyond = Vec::new();
    let mut check = |path: &str| {
        let path = path.trim();
        let first = path.split("::").next().unwrap_or_default();
        let nested = path.contains("::");
        let at_root = !nested || first.starts_with(char::is_uppercase) || matches!(first, "prelude" | "overseer");
        if !at_root {
            beyond.push(format!("kerros::{path}"));
        }
    };
    for (start, _) in source.match_indices("kerros::") {
        let rest = &source[start + "kerros::".len()..];
        match rest.strip_prefix('{') {
            Some(group) => group[..group.find('}').unwrap_or(group.len())].split(',').for_each(&mut check),
            None => check(&rest[..rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')).unwrap_or(rest.len())]),
        }
    }
    beyond
}

#[test]
fn the_app_names_no_fjall_type_and_nothing_of_kerros_beyond_its_root() {
    let source = include_str!("app.rs");
    let code: Vec<&str> = source.lines().filter(|line| !line.trim_start().starts_with("//")).collect();
    for fjall in ["fjall", "lsm_tree"] {
        let named: Vec<&&str> = code.iter().filter(|line| line.contains(fjall)).collect();
        assert!(named.is_empty(), "the app names `{fjall}`: {named:?}");
    }
    assert!(source.contains("kerros::Slice") || source.contains(" Slice,"), "the check reads the app's imports");
    assert_eq!(beyond_the_root(source), Vec::<String>::new());
    assert_eq!(
        beyond_the_root("use kerros::{Slice, space::RawSpace};\nlet x = kerros::testkit::run_dir();"),
        ["kerros::space::RawSpace", "kerros::testkit::run_dir"]
    );
}

//! The suites, found by walking `suites/`, and turning what was asked for into test-name filters.

use std::fs;
use std::path::{Path, PathBuf};

use crate::Result;

pub struct Suite {
    /// Its module path in the test binary, like `email::inbox`
    pub name: String,
    /// The first line of its `//!` header
    pub about: String,
    pub bench: bool,
}

pub struct Suites {
    pub suites: Vec<Suite>,
    /// Folders of suites, like `email`
    groups: Vec<String>,
}

impl Suites {
    pub fn find(testkit: &Path) -> Result<Self> {
        let mut found = Vec::new();
        let mut groups = Vec::new();
        modules(&testkit.join("suites"), "", &mut found, &mut groups)?;
        let mut benches = Vec::new();
        modules(&testkit.join("benches"), "", &mut benches, &mut Vec::new())?;
        let suites = found
            .into_iter()
            .map(|(name, path)| {
                let text = fs::read_to_string(&path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
                let about = text.lines().map_while(|line| line.strip_prefix("//!")).map(str::trim).next();
                Ok(Suite {
                    about: about.unwrap_or_default().to_string(),
                    bench: benches.iter().any(|(bench, _)| *bench == name),
                    name,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            suites,
            groups,
        })
    }

    /// Every suite with what it is, for the runner's help
    pub fn listing(&self) -> String {
        let marks: Vec<&str> = self
            .suites
            .iter()
            .map(|suite| {
                if suite.bench {
                    "bench"
                } else {
                    ""
                }
            })
            .collect();
        let width = self.suites.iter().map(|suite| suite.name.len()).max().unwrap_or(0);
        let marks_width = marks.iter().map(|marks| marks.len()).max().unwrap_or(0);
        let mut listing = String::from("Suites:\n");
        for (suite, marks) in self.suites.iter().zip(&marks) {
            listing += &format!("  {:width$}  {marks:marks_width$}  {}\n", suite.name, suite.about);
        }
        listing
    }

    /// The test-name filters for what was asked for, none for `all`. A suite or a group of them becomes
    /// `<name>::`, so `email::inbox` never also picks `email::inbox_locks`, and longer paths pass as given.
    pub fn filters(&self, asked: &[String]) -> Result<Vec<String>> {
        if asked.iter().any(|arg| arg == "all") {
            if asked.len() > 1 {
                return Err("`all` already runs everything, so it goes alone".to_string());
            }
            return Ok(Vec::new());
        }
        asked
            .iter()
            .map(|arg| {
                let top = arg.split("::").next();
                if !self.suites.iter().any(|suite| suite.name.split("::").next() == top) {
                    return Err(format!("no suite named `{arg}`\n\n{}", self.listing()));
                }
                let named = self.suites.iter().any(|suite| suite.name == *arg) || self.groups.contains(arg);
                Ok(if named {
                    format!("{arg}::")
                } else {
                    arg.clone()
                })
            })
            .collect()
    }

    /// The suites the filters reach into, all of them for none
    pub fn selected<'a>(&'a self, filters: &'a [String]) -> impl Iterator<Item = &'a Suite> {
        self.suites.iter().filter(move |suite| {
            let prefix = format!("{}::", suite.name);
            filters.is_empty() || filters.iter().any(|filter| prefix.starts_with(filter.as_str()) || filter.starts_with(&prefix))
        })
    }
}

impl Suites {
    /// Fails naming each selected suite the binary holds nothing of, which would otherwise list here and quietly run
    /// nothing: one whose module isn't declared in its binary's `main.rs`. For benchmarks, only suites with any count.
    pub fn held(&self, filters: &[String], everything: &[String], bench: bool) -> Result<()> {
        let missing: Vec<&str> = self
            .selected(filters)
            .filter(|suite| !bench || suite.bench)
            .filter(|suite| !everything.iter().any(|name| name.starts_with(&format!("{}::", suite.name))))
            .map(|suite| suite.name.as_str())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let binary = if bench {
            "benches"
        } else {
            "suites"
        };
        Err(format!(
            "the binary holds nothing of `{}`. Declare each with `mod` in src/testkit/{binary}/main.rs (or its folder's mod.rs), \
             and give it at least one {}",
            missing.join("`, `"),
            if bench {
                "benchmark"
            } else {
                "test"
            }
        ))
    }
}

/// What to hand the binary so it runs exactly what was asked for
#[derive(Debug)]
pub struct Picked {
    pub args: Vec<String>,
    /// How many tests or benchmarks that is
    pub count: usize,
}

/// Picks out of `listed`, every name the binary has for this kind of run, the ones a filter starts. libtest
/// keeps a name holding a filter anywhere and divan one its pattern finds anywhere, so `search::` would also
/// run `email::search::…`. Divan's patterns get anchored, and libtest is told to skip each name a filter
/// only finds partway through. A filter that starts no name is refused, so a typo never passes as green.
pub fn pick(listed: &[String], asked: &[String], filters: &[String], kind: &str, bench_root: Option<&str>) -> Result<Picked> {
    for (arg, filter) in asked.iter().zip(filters) {
        if !listed.iter().any(|name| name.starts_with(filter.as_str())) {
            return Err(format!("`{arg}` matches no {kind}"));
        }
    }
    let wanted = |name: &str| filters.is_empty() || filters.iter().any(|filter| name.starts_with(filter.as_str()));
    let count = listed.iter().filter(|name| wanted(name)).count();
    if count == 0 {
        return Err(format!("there's no {kind} to run"));
    }
    if let Some(root) = bench_root {
        let args = filters.iter().map(|filter| format!("^{root}{filter}")).collect();
        return Ok(Picked {
            args,
            count,
        });
    }
    let strays: Vec<&String> = listed
        .iter()
        .filter(|name| !wanted(name) && filters.iter().any(|filter| name.contains(filter.as_str())))
        .collect();
    // A skip is a substring too, so it mustn't catch anything that was asked for
    if let Some(stray) = strays.iter().find(|stray| listed.iter().any(|name| wanted(name) && name.contains(stray.as_str()))) {
        return Err(format!("`{stray}` can't be left out without leaving out a {kind} that was asked for"));
    }
    let mut args = filters.to_vec();
    for stray in strays {
        args.extend(["--skip".to_string(), stray.clone()]);
    }
    Ok(Picked {
        args,
        count,
    })
}

/// The modules under `dir` by path, leaving out each binary's `main.rs` and folders' `mod.rs`
fn modules(dir: &Path, prefix: &str, found: &mut Vec<(String, PathBuf)>, groups: &mut Vec<String>) -> Result<()> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("couldn't list {}: {e}", dir.display()))?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    entries.sort();
    for path in entries {
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let name = format!("{prefix}{stem}");
        if path.is_dir() {
            modules(&path, &format!("{name}::"), found, groups)?;
            groups.push(name);
        } else if path.extension().is_some_and(|ext| ext == "rs") && !matches!(stem, "main" | "mod") {
            found.push((name, path));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suite(name: &str, bench: bool) -> Suite {
        Suite {
            name: name.to_owned(),
            about: String::new(),
            bench,
        }
    }

    fn suites() -> Suites {
        Suites {
            suites: vec![suite("spaces", true), suite("search::parts", false), suite("search::spaces", false)],
            groups: vec!["search".to_owned()],
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// What libtest runs given `args`: every name holding a filter, or every name with none, then without every name
    /// holding a skip, each by substring as libtest matches them
    fn run_by_libtest<'a>(listed: &'a [String], args: &[String]) -> Vec<&'a str> {
        let (mut filters, mut skips) = (Vec::new(), Vec::new());
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--skip" => skips.push(args.next().expect("a skip names what it skips").as_str()),
                filter => filters.push(filter),
            }
        }
        listed
            .iter()
            .map(String::as_str)
            .filter(|name| filters.is_empty() || filters.iter().any(|filter| name.contains(filter)))
            .filter(|name| !skips.iter().any(|skip| name.contains(skip)))
            .collect()
    }

    #[test]
    fn what_was_asked_for_becomes_filters_and_anything_else_is_refused() {
        let suites = suites();
        let filters = |asked: &[&str]| suites.filters(&names(asked));
        assert_eq!(filters(&["spaces"]), Ok(names(&["spaces::"])));
        assert_eq!(filters(&["search"]), Ok(names(&["search::"])));
        assert_eq!(filters(&["search::parts"]), Ok(names(&["search::parts::"])));
        assert_eq!(filters(&["spaces::a_store"]), Ok(names(&["spaces::a_store"])));
        assert_eq!(filters(&["all"]), Ok(Vec::new()));
        for unknown in ["space", "nothing", "spacesx::a", "all_of_it"] {
            assert!(filters(&[unknown]).unwrap_err().starts_with(&format!("no suite named `{unknown}`")), "{unknown}");
        }
        assert!(filters(&["all", "spaces"]).is_err());
    }

    #[test]
    fn libtest_runs_exactly_the_picked_tests() {
        let listed = names(&[
            "spaces::a",
            "spaces::b",
            "search::parts::a",
            "search::spaces::a",
            "search::spaces::b",
            "search::parts::spaces::a",
        ]);
        let suites = suites();
        for asked in [
            &["spaces"][..],
            &["search"],
            &["search::parts"],
            &["search::spaces"],
            &["spaces::a"],
            &["spaces", "search::parts"],
            &["all"],
        ] {
            let asked = names(asked);
            let filters = suites.filters(&asked).unwrap();
            let picked = pick(&listed, &asked, &filters, "test", None).unwrap();
            let wanted: Vec<&str> = listed
                .iter()
                .map(String::as_str)
                .filter(|name| filters.is_empty() || filters.iter().any(|filter| name.starts_with(filter.as_str())))
                .collect();
            assert_eq!(run_by_libtest(&listed, &picked.args), wanted, "{asked:?}");
            assert_eq!(picked.count, wanted.len(), "{asked:?}");
        }
    }

    #[test]
    fn a_filter_that_starts_no_test_is_refused() {
        let listed = names(&["spaces::a"]);
        let asked = names(&["spaces::b"]);
        let filters = suites().filters(&asked).unwrap();
        assert_eq!(pick(&listed, &asked, &filters, "test", None).err(), Some("`spaces::b` matches no test".to_owned()));
    }

    #[test]
    fn a_skip_that_would_leave_out_a_picked_test_is_refused() {
        // Skipping `search::spaces::a`, which `spaces::` only finds partway through, would also skip the picked
        // `spaces::search::spaces::a`
        let listed = names(&["spaces::search::spaces::a", "search::spaces::a"]);
        let asked = names(&["spaces"]);
        let filters = suites().filters(&asked).unwrap();
        assert!(pick(&listed, &asked, &filters, "test", None).unwrap_err().contains("can't be left out"));
    }

    #[test]
    fn a_suite_the_binary_holds_nothing_of_is_refused() {
        let suites = suites();
        let everything = names(&["spaces::a", "search::parts::a"]);
        assert_eq!(
            suites.held(&[], &everything, false).unwrap_err().split('.').next(),
            Some("the binary holds nothing of `search::spaces`")
        );
        assert!(suites.held(&names(&["search::parts::"]), &everything, false).is_ok());
        assert!(suites.held(&[], &names(&["spaces::bench"]), true).is_ok(), "only suites with benchmarks need any");
    }
}

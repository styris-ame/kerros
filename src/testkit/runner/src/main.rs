//! `mise run testkit`: picks suites by name and runs the testkit's test or benchmark binary with the run's settings.

mod suites;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{CommandFactory, FromArgMatches, Parser};

use crate::suites::Suites;

type Result<T> = std::result::Result<T, String>;

const EXAMPLES: &str = "Examples:
  mise run testkit spaces                                one suite
  mise run testkit spaces history                        several
  mise run testkit search                                every suite under search
  mise run testkit all                                   everything
  mise run testkit harness::a_store_opens                one test, or any test-name prefix inside a suite
  mise run testkit backup --stress                       that suite's stress tests only
  mise run testkit backup --bench                        that suite's benchmarks
  mise run testkit harness --mutants src/meta.rs         mutation testing of one file against those suites";

/// The test the crash harness starts its children at, which isn't a test of any suite
const CRASH_CHILD: &str = "crash_child";

#[derive(Parser)]
#[command(
    name = "mise run testkit",
    about = "Runs the testkit's suites. Given nothing, it lists them and runs nothing.",
    after_help = EXAMPLES
)]
struct Args {
    /// Suites (`spaces`, `search::parts`), a group of them (`search`), test-name prefixes inside a suite, or `all`
    #[arg(value_name = "SUITE")]
    suites: Vec<String>,
    /// Run only the chosen suites' stress tests, the ignored `stress_` ones
    #[arg(long, conflicts_with = "bench")]
    stress: bool,
    /// Run the chosen suites' benchmarks instead of their tests
    #[arg(long, conflicts_with = "mutants")]
    bench: bool,
    /// Mutation testing of this file, relative to kerros's folder, against the chosen suites. It edits the source in
    /// place.
    #[arg(long, value_name = "FILE", conflicts_with = "stress")]
    mutants: Option<PathBuf>,
    /// With --mutants, only the mutants whose names match this regex, like `abandon_migration`. Given more than once,
    /// those matching any of them.
    #[arg(long, value_name = "REGEX", requires = "mutants")]
    only: Vec<String>,
    /// The seed every randomized test draws from, passed on as `TESTKIT_SEED`. Each run picks a fresh one unless it's
    /// given, and says which it was, so a run that found something can be repeated exactly.
    #[arg(long, env = "TESTKIT_SEED")]
    seed: Option<u64>,
    /// Passed to the test binary as is
    #[arg(last = true, value_name = "ARGS")]
    passthrough: Vec<String>,
}

impl Args {
    /// The run's seed, given or picked as it started
    fn seed(&self) -> u64 {
        self.seed.expect("the seed is picked before the run starts")
    }
}

/// A seed of its own for a run that wasn't given one, short enough to type back in
fn fresh_seed() -> u64 {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_nanos()).unwrap_or_default();
    u64::try_from((nanos ^ u128::from(std::process::id())) % 1_000_000_000).unwrap_or(1)
}

fn main() -> ExitCode {
    // Ctrl-C reaches cargo and the tests as well, so the runner outlives them and still deletes the run's folder
    if let Err(e) = ctrlc::set_handler(|| {}) {
        eprintln!("testkit: Ctrl-C would leave the run's folder behind, for the next run to clear: {e}");
    }
    let testkit = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the runner sits in testkit/");
    let kerros = testkit.ancestors().nth(2).expect("testkit sits in src/");
    let suites = match Suites::find(testkit) {
        Ok(suites) => suites,
        Err(e) => {
            eprintln!("testkit: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut command = Args::command().before_help(suites.listing());
    let mut args = Args::from_arg_matches(&command.clone().get_matches()).unwrap_or_else(|e| e.exit());
    args.seed.get_or_insert_with(fresh_seed);
    if args.suites.is_empty() {
        command.print_help().expect("stdout takes the help");
        return ExitCode::SUCCESS;
    }
    run(&args, &suites, kerros).unwrap_or_else(|e| {
        eprintln!("testkit: {e}");
        ExitCode::FAILURE
    })
}

fn run(args: &Args, suites: &Suites, kerros: &Path) -> Result<ExitCode> {
    let filters = suites.filters(&args.suites)?;
    if args.bench && !suites.selected(&filters).any(|suite| suite.bench) {
        return Err(format!("none of `{}` has benchmarks", args.suites.join(" ")));
    }
    let kind = match (args.bench, args.stress) {
        (true, _) => "benchmark",
        (false, true) => "stress test",
        (false, false) => "test",
    };
    if let Some(widening) = args.passthrough.iter().find(|arg| !arg.starts_with('-') || arg.contains("ignored")) {
        return Err(format!(
            "`{widening}` after `--` would run more than the suites asked for. Name tests before `--`, as a suite's path like \
             `harness::a_store`, and stress tests with --stress"
        ));
    }
    let listed = list(args, kerros)?;
    suites.held(&filters, &listed.everything, args.bench)?;
    let picked = suites::pick(&listed.runnable, &args.suites, &filters, kind, args.bench.then_some(BENCH_ROOT))?;
    if let Some(file) = &args.mutants {
        return mutants(args, kerros, file, picked.args);
    }

    let (run_dir, lock) = run_dir(kerros)?;
    let plural = if picked.count == 1 {
        ""
    } else {
        "s"
    };
    println!("Running {} {kind}{plural} with seed {}, sharing {}", picked.count, args.seed(), run_dir.display());
    let mut cargo = binary(args, kerros);
    cargo.args(args.stress.then_some("--ignored")).args(picked.args).args(&args.passthrough);
    if !args.bench {
        cargo.args(skip_crash_child(&filters));
    }
    cargo.env("TESTKIT_SEED", args.seed().to_string()).env("TESTKIT_RUN_DIR", &run_dir);
    temp_in(&mut cargo, &run_dir);
    let status = cargo.status();

    report_crash_points(&run_dir);
    drop(lock);
    remove_run_dir(&run_dir);
    println!("\nSeed {}. To run this again:\n  {}", args.seed(), rerun(args));
    let code = status.map_err(|e| format!("couldn't run cargo: {e}"))?.code().unwrap_or(1);
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

/// Runs cargo-mutants in place over `file` against the picked tests, which means editing the source where it is
fn mutants(args: &Args, kerros: &Path, file: &Path, tests: Vec<String>) -> Result<ExitCode> {
    if !kerros.join(file).is_file() {
        return Err(format!("there's no {} in kerros", file.display()));
    }
    let mut cargo = Command::new("cargo");
    cargo
        .current_dir(kerros)
        // Its report lands in .tmp/mutants.out, with the run's other temporary files
        .args([
            "mutants",
            "--in-place",
            "--package",
            "kerros",
            "--config",
            "src/testkit/mutants.toml",
            "--output",
            ".tmp",
            "--file",
        ])
        .arg(file);
    for only in &args.only {
        cargo.args(["--re", only]);
    }
    // On every cargo call, since what follows `--` reaches only the tests and the build would make every test target
    cargo.args(["--cargo-arg=--test", "--cargo-arg=testkit"]);
    let skip = skip_crash_child(&tests);
    cargo.args(["--", "--"]).args(tests).args(skip).args(&args.passthrough);
    cargo.env("TESTKIT_SEED", args.seed().to_string());
    // A mutant's tests killed at their timeout leave their stores behind, which go with the run's folder
    let (run_dir, lock) = run_dir(kerros)?;
    cargo.env("TESTKIT_RUN_DIR", &run_dir);
    temp_in(&mut cargo, &run_dir);
    println!("Mutation testing {} against `{}`", file.display(), args.suites.join(" "));
    let code = cargo.status().map_err(|e| format!("couldn't run cargo mutants, which `mise install` sets up: {e}"))?.code();
    drop(lock);
    remove_run_dir(&run_dir);
    println!("\nSeed {}. To run this again:\n  {}", args.seed(), rerun(args));
    Ok(ExitCode::from(u8::try_from(code.unwrap_or(1)).unwrap_or(1)))
}

/// What leaves the crash child's entry out of a run of every test, which `--stress` would otherwise run, as it's
/// ignored. A skip is a substring, so it's made exact, which only a run with no filters can be. Any filter is a suite's
/// path, which the entry's name never starts with.
fn skip_crash_child(filters: &[String]) -> Vec<&'static str> {
    match filters.is_empty() {
        true => vec!["--exact", "--skip", CRASH_CHILD],
        false => Vec::new(),
    }
}

/// The test or benchmark binary through cargo, ready for its own arguments
fn binary(args: &Args, kerros: &Path) -> Command {
    let mut cargo = Command::new("cargo");
    cargo.current_dir(kerros);
    if args.bench {
        cargo.args(["bench", "--features", "testkit", "--bench", "testkit", "--"]);
    } else {
        cargo.args(["test", "--features", "testkit", "--test", "testkit", "--", "--nocapture"]);
    }
    cargo
}

/// What the binary holds
struct Listed {
    /// What this kind of run can run: the tests that aren't ignored, the ignored ones for `--stress`, or the benchmarks
    runnable: Vec<String>,
    /// Every test, ignored ones included, or every benchmark
    everything: Vec<String>,
}

/// Every name the binary has, building it first. The real run after it builds nothing.
fn list(args: &Args, kerros: &Path) -> Result<Listed> {
    let names = |extra: &[&str]| -> Result<Vec<String>> {
        // Divan only takes `--format terse` from nextest, which it knows by this
        let output = binary(args, kerros)
            .args(["--list", "--format", "terse"])
            .args(extra)
            .env("NEXTEST", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| format!("couldn't run cargo: {e}"))?;
        if !output.status.success() {
            return Err("the testkit binary didn't build, or couldn't list what it holds".to_string());
        }
        let (root, suffix) = if args.bench {
            (BENCH_ROOT, ": benchmark")
        } else {
            ("", ": test")
        };
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_suffix(suffix)?.strip_prefix(root))
            .filter(|name| *name != CRASH_CHILD)
            .map(String::from)
            .collect())
    };
    // libtest lists ignored tests too without saying so, though a run without `--ignored` leaves them out
    let everything = names(&[])?;
    let runnable = match args.bench {
        true => everything.clone(),
        false => {
            let ignored = names(&["--ignored"])?;
            everything.iter().filter(|name| ignored.contains(name) == args.stress).cloned().collect()
        }
    };
    Ok(Listed {
        runnable,
        everything,
    })
}

/// Divan names every benchmark under the binary's own name as well, which libtest leaves out
const BENCH_ROOT: &str = "testkit::";

const RUN_PREFIX: &str = "kerros-testkit-";

/// Has what `cargo` runs keep its temporary files in `dir`, on the project's drive rather than the system's
fn temp_in(cargo: &mut Command, dir: &Path) {
    for name in ["TEMP", "TMP", "TMPDIR"] {
        cargo.env(name, dir);
    }
}

/// The run's own folder under `.tmp`, which the tests share and keep their stores in, and which libtest has no
/// end-of-run hook to delete. The runner holds a lock in it while it lives, so the folders of runs that were killed get
/// cleared here instead.
fn run_dir(kerros: &Path) -> Result<(PathBuf, File)> {
    let temp = kerros.join(".tmp");
    for entry in std::fs::read_dir(&temp).into_iter().flatten().flatten() {
        if !entry.file_name().to_string_lossy().starts_with(RUN_PREFIX) {
            continue;
        }
        let path = entry.path();
        let abandoned = match File::open(path.join(".lock")) {
            Ok(lock) => lock.try_lock().is_ok(),
            // Too new to hold its lock yet, or left by a run killed before it took one
            Err(_) => entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|at| at.elapsed().unwrap_or_default().as_secs() > 60),
        };
        if abandoned {
            std::fs::remove_dir_all(&path).ok();
        }
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_nanos()).unwrap_or_default();
    let dir = temp.join(format!("{RUN_PREFIX}{}-{nanos}", std::process::id()));
    let made = |e: std::io::Error| format!("couldn't make {}: {e}", dir.display());
    std::fs::create_dir_all(&dir).map_err(made)?;
    let lock = File::create(dir.join(".lock")).map_err(made)?;
    lock.lock().map_err(made)?;
    Ok((dir, lock))
}

/// Prints which of kerros's named crash points the run's tests reached, in this process or a crash child, from the
/// markers they left in `crash-points` in the run's folder, and which none did
fn report_crash_points(run_dir: &Path) {
    let folder = run_dir.join("crash-points");
    let Ok(points) = std::fs::read_to_string(folder.join("points")) else {
        return;
    };
    let (reached, missed): (Vec<&str>, Vec<&str>) = points.lines().partition(|point| folder.join(point).is_file());
    println!("\nCrash points reached: {} of {}", reached.len(), reached.len() + missed.len());
    match missed.is_empty() {
        true => println!("Every crash point was reached"),
        false => println!("Never reached: {}", missed.join(", ")),
    }
}

/// Deletes the run's folder once cargo has exited, however the run went
fn remove_run_dir(dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(dir) {
        eprintln!("testkit: couldn't delete the run's folder {}: {e}", dir.display());
    }
}

/// The command that repeats this run, with its seed
fn rerun(args: &Args) -> String {
    let mut parts = vec!["mise run testkit".to_string()];
    parts.extend(args.suites.iter().cloned());
    parts.extend(args.stress.then(|| "--stress".to_string()));
    parts.extend(args.bench.then(|| "--bench".to_string()));
    parts.extend(args.mutants.as_ref().map(|file| format!("--mutants {}", file.display())));
    parts.extend(args.only.iter().map(|only| format!("--only {only}")));
    parts.push(format!("--seed {}", args.seed()));
    if !args.passthrough.is_empty() {
        parts.push("--".to_string());
        parts.extend(args.passthrough.iter().cloned());
    }
    parts.join(" ")
}

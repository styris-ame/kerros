//! The testkit's one benchmark binary. Each suite's benchmarks are a module named like the suite.

mod backup;

fn main() {
    divan::main();
}

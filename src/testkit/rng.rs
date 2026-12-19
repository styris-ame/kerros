//! A seeded rng that logs every choice it makes with the step it was made in, so a failing random run says exactly what
//! it did and can be repeated from its seed.

use std::fmt::{Debug, Display};
use std::ops::RangeBounds;

/// How many of the last log lines a failure report shows
const SHOWN: usize = 60;

pub struct Rng {
    inner: fastrand::Rng,
    seed: u64,
    step: usize,
    /// What each step was, then every choice made in it
    log: Vec<String>,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self {
            inner: fastrand::Rng::with_seed(seed),
            seed,
            step: 0,
            log: Vec::new(),
        }
    }

    /// Starts the next step, logged as `what`
    pub fn step(&mut self, what: impl Display) {
        self.step += 1;
        self.log.push(format!("step {}: {what}", self.step));
    }

    /// Logs a choice made in the current step
    fn chose<T: Debug>(&mut self, why: &str, value: T) -> T {
        self.log.push(format!("  {}: {why} = {value:?}", self.step));
        value
    }

    /// A number in `range`
    pub fn range(&mut self, range: impl RangeBounds<u64>, why: &str) -> u64 {
        let value = self.inner.u64(range);
        self.chose(why, value)
    }

    /// An index below `len`, which has to be at least 1
    pub fn below(&mut self, len: usize, why: &str) -> usize {
        let value = self.inner.usize(..len);
        self.chose(why, value)
    }

    /// Whether something with a `percent` chance happens
    pub fn chance(&mut self, percent: u8, why: &str) -> bool {
        let value = self.inner.u8(..100) < percent;
        self.chose(why, value)
    }

    /// One of `items`, which can't be empty
    pub fn pick<'a, T: Debug>(&mut self, items: &'a [T], why: &str) -> &'a T {
        let index = self.inner.usize(..items.len());
        self.chose(why, &items[index])
    }

    /// Every step and choice so far
    pub fn log(&self) -> &[String] {
        &self.log
    }

    /// `failure` with the seed and step it happened at, and the end of the log that led to it
    pub fn report(&self, failure: impl Display) -> String {
        let from = self.log.len().saturating_sub(SHOWN);
        let skipped = match from {
            0 => String::new(),
            from => format!("…{from} earlier lines\n"),
        };
        format!(
            "{failure}\nat step {} of the run with seed {} (mise run testkit … --seed {})\n{skipped}{}",
            self.step,
            self.seed,
            self.seed,
            self.log[from..].join("\n")
        )
    }
}

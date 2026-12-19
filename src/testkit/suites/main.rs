//! The testkit's one test binary. Each suite is a module, so `mise run testkit <suite>` is a name filter.

mod backup;
mod compile_fail;
mod crashes;
mod derived;
mod harness;
mod history;
mod history_scale;
mod key_prefix;
mod meta;
mod migrations;
mod search;
mod space_api;
mod spaces;
mod startup;
mod surface;
mod upgrades;

kerros::crash_child!();

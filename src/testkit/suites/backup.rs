//! Backups: an archive holds every row of every keyspace the store has

use kerros::testkit::{assert_none, scenarios};

#[test]
fn a_backup_holds_every_row() {
    assert_none("the archive", &scenarios::a_backup_holds_every_row(2, 2_000, 16).unwrap());
}

/// About 16 KiB is counted per row, so a keyspace of past 16,300 rows writes a batch of the export before its end
#[test]
#[ignore = "stress"]
fn stress_a_backup_past_a_batch_holds_every_row() {
    assert_none("the archive", &scenarios::a_backup_holds_every_row(2, 20_000, 16).unwrap());
}

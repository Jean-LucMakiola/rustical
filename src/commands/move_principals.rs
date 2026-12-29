use crate::config::{Config, DataStoreConfig};
use anyhow::{Context, bail};
use clap::Parser;
use rustical_store_sqlite::{MoveOutcome, PrincipalMove, describe, move_principals, open_db_pool};
use std::{
    io::{Read, Write},
    path::PathBuf,
};

#[derive(Parser, Debug)]
#[command(group(clap::ArgGroup::new("what").required(true).multiple(true).args(["from", "list"])))]
pub struct MoveArgs {
    #[arg(requires = "to", conflicts_with = "list", help = "The present id")]
    pub from: Option<String>,
    #[arg(requires = "from", help = "The new id")]
    pub to: Option<String>,
    #[arg(
        long,
        value_name = "FILE",
        help = "Move all principals in this file: one per line, the present id, a tab, the new id. '-' reads the standard input"
    )]
    pub list: Option<PathBuf>,
    #[arg(long, help = "Only show what would happen")]
    pub dry_run: bool,
}

fn read_list(list: &str) -> anyhow::Result<Vec<PrincipalMove>> {
    let mut moves = vec![];
    for (number, line) in list.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut ids = line.split('\t');
        match (ids.next(), ids.next(), ids.next()) {
            (Some(from), Some(to), None) if !from.is_empty() && !to.is_empty() => {
                moves.push(PrincipalMove {
                    from: from.to_owned(),
                    to: to.to_owned(),
                });
            }
            _ => bail!("Line {} is not two ids with a tab between them", number + 1),
        }
    }
    if moves.is_empty() {
        bail!("The list is empty");
    }
    Ok(moves)
}

fn moves(args: MoveArgs) -> anyhow::Result<Vec<PrincipalMove>> {
    if let (Some(from), Some(to)) = (args.from, args.to) {
        return Ok(vec![PrincipalMove { from, to }]);
    }
    let path = args.list.context("Nothing to move")?;
    let list = if path.as_os_str() == "-" {
        let mut list = String::new();
        std::io::stdin().read_to_string(&mut list)?;
        list
    } else {
        std::fs::read_to_string(&path).with_context(|| format!("Cannot read {}", path.display()))?
    };
    read_list(&list)
}

/// Does not use the stores: they migrate and repair the database, also for a move that is refused
#[allow(clippy::missing_errors_doc)]
pub async fn cmd_move(args: MoveArgs, config: &Config) -> anyhow::Result<()> {
    let dry_run = args.dry_run;
    let moves = moves(args)?;
    let DataStoreConfig::Sqlite(sqlite) = &config.data_store;
    let db = open_db_pool(&sqlite.db_url).await?;
    let result = move_principals(&db, &moves, dry_run).await;
    db.close().await;
    let outcomes = result.context("Nothing was changed")?;

    // It is done, so output that nobody reads must not look like a failure
    let _ = report(&moves, outcomes, dry_run);
    Ok(())
}

fn report(
    moves: &[PrincipalMove],
    outcomes: Vec<MoveOutcome>,
    dry_run: bool,
) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    let mut count = 0;
    for (PrincipalMove { from, to }, outcome) in moves.iter().zip(outcomes) {
        match outcome {
            MoveOutcome::MovedBefore => {
                writeln!(out, "{from} -> {to}: moved before, nothing to do")?;
            }
            MoveOutcome::Moved { replaced, content } => {
                count += 1;
                let content = if content.is_empty() {
                    "has nothing".to_owned()
                } else {
                    describe(&content)
                };
                let replaced = if replaced {
                    " (replaces an empty principal)"
                } else {
                    ""
                };
                writeln!(out, "{from} -> {to}{replaced}: {content}")?;
            }
        }
    }
    if dry_run {
        writeln!(out, "Dry run: {count} would be moved, nothing was changed")
    } else {
        writeln!(out, "{count} moved")
    }
}

#[cfg(test)]
mod tests {
    use super::read_list;

    #[test]
    fn test_read_list() {
        let moves = read_list("anna\t1\r\n\n  \nben smith\t2").unwrap();
        let moves: Vec<_> = moves.iter().map(|m| (&*m.from, &*m.to)).collect();
        assert_eq!(moves, [("anna", "1"), ("ben smith", "2")]);
        for list in [
            "",
            "\n",
            "anna 1",
            "anna",
            "anna\t1\t2",
            "\t1",
            "anna\t",
            "a\t1\nb",
        ] {
            assert!(read_list(list).is_err(), "{list:?}");
        }
    }
}

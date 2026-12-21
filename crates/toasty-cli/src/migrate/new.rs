use super::generate::{carry_comments, write_migration};
use crate::{Flavor, Project, extract};
use anyhow::{Context, Result};
use clap::Parser;
use console::style;
use std::fs;
use toasty::db::Capability;
use toasty::migration::{self, History, Snapshot};
use toasty::schema::{db::Schema, diff};

/// The only content of a new hand-written migration. The line is a comment, so
/// a file nobody edited applies as a no-op.
const PLACEHOLDER: &str = "-- Write this migration's SQL here.\n";

/// Creates a migration the models do not imply, to be written by hand.
///
/// Some SQL cannot be declared on a model: a trigger, a backfill, a virtual
/// table, a column default. This command writes the next numbered migration
/// file holding only a comment, a snapshot equal to the previous one, and the
/// history entry, exactly as `generate` lays down a generated migration. Write
/// the SQL in the file afterwards.
///
/// The command compiles the target package and extracts its schema, as
/// `generate` does, and refuses when the models differ from the latest
/// snapshot. Run `generate` first, so that a change to the models never hides
/// in a hand-written step.
///
/// It asks no questions, so it runs without a terminal.
#[derive(Parser, Debug)]
pub struct NewCommand {
    /// Name for the migration
    name: String,

    /// Database flavor to compare the models' schema for
    #[arg(long, value_enum)]
    flavor: Option<Flavor>,

    /// Bin target to extract the schema from, when the package has several
    #[arg(long)]
    bin: Option<String>,
}

/// Fails when the migration from `previous` to `schema` would not be empty,
/// so a hand-written migration never carries a change to the models.
fn check_unchanged(previous: &Schema, schema: &Schema, capability: &Capability) -> Result<()> {
    if migration::generate(capability, previous, schema, &diff::RenameHints::default()).is_some() {
        anyhow::bail!(
            "the models differ from the latest snapshot; run `toasty migrate generate` first, \
             so that a model change is not hidden in a hand-written migration"
        );
    }
    Ok(())
}

impl NewCommand {
    pub(crate) fn run(self, project: &Project) -> Result<()> {
        println!();
        println!(
            "  {}",
            style("New Hand-written Migration")
                .cyan()
                .bold()
                .underlined()
        );
        println!();

        let history_path = project.history_file_path();
        let mut history = History::load_or_default(&history_path)?;

        let previous = history
            .entries()
            .last()
            .map(|entry| Snapshot::load(project.snapshots_dir().join(&entry.snapshot_name)))
            .transpose()?
            .unwrap_or_else(|| Snapshot::new(Schema::default()));

        let flavor = project.flavor(self.flavor)?;
        let mut schema = extract::extract_schema(project, flavor, self.bin.as_deref())?;

        // As in `generate`: without schema comments, a comment-only change to
        // the models is not a change.
        if !project.config.migration.schema_comments {
            carry_comments(&previous.schema, &mut schema, &diff::RenameHints::default());
        }
        check_unchanged(&previous.schema, &schema, flavor.capability())?;

        fs::create_dir_all(project.migrations_dir())?;
        fs::create_dir_all(project.snapshots_dir())?;
        fs::create_dir_all(history_path.parent().unwrap())?;

        let migration_name = write_migration(
            project,
            &mut history,
            Some(&self.name),
            PLACEHOLDER,
            &previous
                .to_toml_string()
                .context("serializing the snapshot")?,
        )?;

        println!();
        println!(
            "  {}",
            style(format!(
                "Migration '{migration_name}' created; write its SQL in {}",
                project.migrations_dir().join(&migration_name).display()
            ))
            .green()
            .bold()
        );
        println!();

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate::fixtures::{schema, table};
    use crate::{Config, Features};
    use tempfile::{TempDir, tempdir};
    use toasty::schema::db::Migration;

    fn project(dir: &TempDir) -> Project {
        Project {
            package_name: "app".to_string(),
            package_root: dir.path().to_path_buf(),
            workspace_root: dir.path().to_path_buf(),
            bin_names: vec![],
            has_lib: true,
            config: Config::new(),
            features: Features::default(),
        }
    }

    fn create_dirs(project: &Project) {
        fs::create_dir_all(project.migrations_dir()).unwrap();
        fs::create_dir_all(project.snapshots_dir()).unwrap();
    }

    fn history(project: &Project) -> History {
        History::load_or_default(project.history_file_path()).unwrap()
    }

    fn articles() -> Schema {
        schema(vec![table(0, "articles", &["title"], &[])])
    }

    /// Lays down a generated first migration, as `generate` does.
    fn generate_first(project: &Project, schema: &Schema) -> Snapshot {
        let generated = migration::generate(
            &Capability::SQLITE,
            &Schema::default(),
            schema,
            &diff::RenameHints::default(),
        )
        .unwrap();
        let Migration::Sql(sql) = generated.migration;
        write_migration(
            project,
            &mut history(project),
            Some("articles"),
            &format!("{sql}\n"),
            &generated.snapshot.to_toml_string().unwrap(),
        )
        .unwrap();
        generated.snapshot
    }

    #[test]
    fn unchanged_models_are_accepted() {
        check_unchanged(&articles(), &articles(), &Capability::SQLITE).unwrap();
    }

    #[test]
    fn changed_models_are_refused() {
        let changed = schema(vec![
            table(0, "articles", &["title"], &[]),
            table(1, "authors", &["name"], &[]),
        ]);

        let err = check_unchanged(&articles(), &changed, &Capability::SQLITE)
            .unwrap_err()
            .to_string();

        assert!(err.contains("toasty migrate generate"), "{err}");
    }

    #[test]
    fn models_that_were_never_generated_are_refused() {
        let err = check_unchanged(&Schema::default(), &articles(), &Capability::SQLITE)
            .unwrap_err()
            .to_string();

        assert!(err.contains("toasty migrate generate"), "{err}");
    }

    #[test]
    fn a_comment_carried_from_the_snapshot_is_not_a_change() {
        // PostgreSQL stores comments, so a declared one would be a change;
        // without schema comments `new` carries the snapshot's, as `generate`.
        let previous = articles();
        let mut next = articles();
        next.tables[0].comment = Some("Declared".to_string());
        assert!(check_unchanged(&previous, &next, &Capability::POSTGRESQL).is_err());

        carry_comments(&previous, &mut next, &diff::RenameHints::default());

        check_unchanged(&previous, &next, &Capability::POSTGRESQL).unwrap();
    }

    #[test]
    fn a_new_migration_has_a_comment_for_its_sql_and_the_previous_snapshot() {
        let dir = tempdir().unwrap();
        let project = project(&dir);
        create_dirs(&project);
        let snapshot = generate_first(&project, &articles());

        let name = write_migration(
            &project,
            &mut history(&project),
            Some("search_index"),
            PLACEHOLDER,
            &snapshot.to_toml_string().unwrap(),
        )
        .unwrap();

        assert_eq!(name, "0001_search_index.sql");
        let history = history(&project);
        let entries = history.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].name, "0001_search_index.sql");
        assert_eq!(entries[1].snapshot_name, "0001_snapshot.toml");
        assert_ne!(entries[0].id, entries[1].id);

        let sql = fs::read_to_string(project.migrations_dir().join(&entries[1].name)).unwrap();
        assert_eq!(sql, PLACEHOLDER);
        // Applied as it is, the file sends the database nothing.
        assert!(Migration::Sql(sql).statements().is_empty());

        let snapshots = project.snapshots_dir();
        assert_eq!(
            fs::read_to_string(snapshots.join("0001_snapshot.toml")).unwrap(),
            fs::read_to_string(snapshots.join("0000_snapshot.toml")).unwrap(),
        );
    }

    #[test]
    fn a_new_migration_is_numbered_after_the_latest_one() {
        let dir = tempdir().unwrap();
        let project = project(&dir);
        create_dirs(&project);
        let snapshot = generate_first(&project, &articles())
            .to_toml_string()
            .unwrap();

        for name in ["first", "second"] {
            write_migration(
                &project,
                &mut history(&project),
                Some(name),
                PLACEHOLDER,
                &snapshot,
            )
            .unwrap();
        }

        let names: Vec<_> = history(&project)
            .entries()
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        assert_eq!(
            names,
            ["0000_articles.sql", "0001_first.sql", "0002_second.sql"]
        );
    }
}

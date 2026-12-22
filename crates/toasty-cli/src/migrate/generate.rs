use super::answers::{self, Answer, Answers, Kind, Question, qualified_name};
use crate::{Flavor, Project, extract, theme::dialoguer_theme, utility::is_interactive};
use anyhow::{Context, Result};
use clap::Parser;
use console::style;
use dialoguer::{Confirm, Select};
use hashbrown::{HashMap, HashSet};
use rand::RngExt;
use std::fs;
use toasty::migration::{self, History, HistoryEntry, Snapshot};
use toasty::schema::{
    db::{ColumnId, IndexId, Migration, Schema, TableId},
    diff,
};

/// Generates a new SQL migration from the current schema diff.
///
/// Compiles the target package, extracts its schema, and compares it against
/// the most recent snapshot. If there are differences, generates a SQL
/// migration file, writes a new snapshot, and updates the history file.
///
/// When the diff contains dropped-and-added tables, columns, or indices, the
/// command asks whether these are renames rather than drop-then-create pairs.
/// Choosing to drop must be confirmed, and the confirmation defaults to no.
///
/// The questions can be answered with the `--rename-*` and `--drop-*` flags
/// instead, which lets the command run without a terminal. Without a terminal,
/// a question that no flag answers is an error: the command never assumes
/// that something was dropped.
///
/// A table in a database schema is named `schema.name`, in the questions and in
/// the flags.
///
/// If no schema changes are detected, the command exits without creating any
/// files.
#[derive(Parser, Debug)]
pub struct GenerateCommand {
    /// Database flavor to generate the migration for
    #[arg(long, value_enum)]
    flavor: Option<Flavor>,

    /// Name for the migration
    #[arg(short, long)]
    name: Option<String>,

    /// Bin target to extract the schema from, when the package has several
    #[arg(long)]
    bin: Option<String>,

    /// Answer that a table was renamed: `old=new`. Can be repeated.
    #[arg(long, value_name = "OLD=NEW")]
    rename_table: Vec<String>,

    /// Answer that a column was renamed: `table.old=new`, with the table's
    /// name in the previous snapshot. Can be repeated.
    #[arg(long, value_name = "TABLE.OLD=NEW")]
    rename_column: Vec<String>,

    /// Answer that an index was renamed: `table.old=new`, with the table's
    /// name in the previous snapshot. Can be repeated.
    #[arg(long, value_name = "TABLE.OLD=NEW")]
    rename_index: Vec<String>,

    /// Answer that a table was dropped: `name`. Can be repeated.
    #[arg(long, value_name = "NAME")]
    drop_table: Vec<String>,

    /// Answer that a column was dropped: `table.name`. Can be repeated.
    #[arg(long, value_name = "TABLE.NAME")]
    drop_column: Vec<String>,

    /// Answer that an index was dropped: `table.name`. Can be repeated.
    #[arg(long, value_name = "TABLE.NAME")]
    drop_index: Vec<String>,
}

/// Asks one question at the terminal.
type Ask<'a> = &'a mut dyn FnMut(&Question) -> Result<Answer>;

/// Answers a question from the flags, or else at the terminal. Without a
/// terminal, the question is recorded in `unanswered` and answered with a
/// placeholder; the caller must fail before it generates anything.
fn resolve(
    question: Question,
    answers: &mut Answers,
    ask: &mut Option<Ask<'_>>,
    unanswered: &mut Vec<Question>,
) -> Result<Answer> {
    if let Some(answer) = answers.answer(&question)? {
        return Ok(answer);
    }

    match ask {
        Some(ask) => ask(&question).with_context(|| format!("no answer was read for: {question}")),
        None => {
            unanswered.push(question);
            Ok(Answer::Drop)
        }
    }
}

/// A rename the user confirmed, to be added to the hints.
enum Rename {
    Table(TableId, TableId),
    Column(ColumnId, ColumnId),
    Index(IndexId, IndexId),
}

/// Drops the user has already confirmed, so they are not asked about again.
#[derive(Default)]
struct ConfirmedDrops {
    tables: HashSet<TableId>,
    columns: HashMap<TableId, HashSet<ColumnId>>,
    indices: HashMap<TableId, HashSet<IndexId>>,
}

/// Collects rename hints by asking about potential renames: from the flags in
/// `answers`, then at the terminal through `ask`. With no `ask`, a question the
/// flags do not answer is an error.
fn collect_rename_hints(
    previous_schema: &Schema,
    schema: &Schema,
    answers: &mut Answers,
    mut ask: Option<Ask<'_>>,
) -> Result<diff::RenameHints> {
    let mut hints = diff::RenameHints::default();
    let mut confirmed = ConfirmedDrops::default();
    let mut unanswered = Vec::new();

    answers.refuse_ambiguous(previous_schema, schema)?;

    // Every confirmed rename changes the diff, so it is regenerated and the
    // remaining questions asked against the new one.
    loop {
        let diff = diff::Schema::from(previous_schema, schema, &hints);
        let Some(rename) =
            ask_next_rename(&diff, &mut confirmed, answers, &mut ask, &mut unanswered)?
        else {
            break;
        };

        match rename {
            Rename::Table(from, to) => hints.add_table_hint(from, to),
            Rename::Column(from, to) => hints.add_column_hint(from, to),
            Rename::Index(from, to) => hints.add_index_hint(from, to),
        }
    }

    // A flag that matched nothing is reported with the questions it was meant
    // for: a misspelled name leaves both behind.
    let leftover = answers.finish().err();
    if !unanswered.is_empty() {
        let mut message = answers::unanswered(&unanswered).to_string();
        if let Some(leftover) = leftover {
            message.push('\n');
            message.push_str(&leftover.to_string());
        }
        anyhow::bail!(message);
    }
    if let Some(leftover) = leftover {
        return Err(leftover);
    }

    Ok(hints)
}

/// Walks the diff asking about each dropped table, column, and index that has
/// an added counterpart, until a question is answered with a rename. Returns
/// `None` once every drop has been confirmed.
///
/// Every dropped item is noted in the answers, with an added counterpart or
/// not, so a `--drop-*` flag for a plain drop is not reported as unused.
fn ask_next_rename(
    diff: &diff::Schema<'_>,
    confirmed: &mut ConfirmedDrops,
    answers: &mut Answers,
    ask: &mut Option<Ask<'_>>,
    unanswered: &mut Vec<Question>,
) -> Result<Option<Rename>> {
    let added_tables: Vec<_> = diff
        .tables()
        .iter()
        .filter_map(|item| match item {
            diff::Table::Create(table) => Some(*table),
            _ => None,
        })
        .collect();

    for item in diff.tables() {
        let diff::Table::Drop(dropped) = item else {
            continue;
        };
        let missing = qualified_name(dropped);
        answers.note_dropped(Kind::Table, None, &missing);
        if added_tables.is_empty() || confirmed.tables.contains(&dropped.id) {
            continue;
        }

        let question = Question {
            kind: Kind::Table,
            scope: None,
            missing,
            candidates: added_tables.iter().map(|t| qualified_name(t)).collect(),
        };
        match resolve(question, answers, ask, unanswered)? {
            Answer::Rename(to) => return Ok(Some(Rename::Table(dropped.id, added_tables[to].id))),
            Answer::Drop => {
                confirmed.tables.insert(dropped.id);
            }
        }
    }

    for item in diff.tables() {
        let diff::Table::Alter {
            previous,
            columns,
            indices,
            ..
        } = item
        else {
            continue;
        };
        let scope = qualified_name(previous);

        let added_columns: Vec<_> = columns
            .iter()
            .filter_map(|item| match item {
                diff::Column::Add(column) => Some(*column),
                _ => None,
            })
            .collect();

        let confirmed_columns = confirmed.columns.entry(previous.id).or_default();
        for item in columns {
            let diff::Column::Drop(dropped) = item else {
                continue;
            };
            answers.note_dropped(Kind::Column, Some(&scope), &dropped.name);
            if added_columns.is_empty() || confirmed_columns.contains(&dropped.id) {
                continue;
            }

            let question = Question {
                kind: Kind::Column,
                scope: Some(scope.clone()),
                missing: dropped.name.clone(),
                candidates: added_columns.iter().map(|c| c.name.clone()).collect(),
            };
            match resolve(question, answers, ask, unanswered)? {
                Answer::Rename(to) => {
                    return Ok(Some(Rename::Column(dropped.id, added_columns[to].id)));
                }
                Answer::Drop => {
                    confirmed_columns.insert(dropped.id);
                }
            }
        }

        let added_indices: Vec<_> = indices
            .iter()
            .filter_map(|item| match item {
                diff::Index::Create(index) => Some(*index),
                _ => None,
            })
            .collect();

        let confirmed_indices = confirmed.indices.entry(previous.id).or_default();
        for item in indices {
            let diff::Index::Drop(dropped) = item else {
                continue;
            };
            answers.note_dropped(Kind::Index, Some(&scope), &dropped.name);
            if added_indices.is_empty() || confirmed_indices.contains(&dropped.id) {
                continue;
            }

            let question = Question {
                kind: Kind::Index,
                scope: Some(scope.clone()),
                missing: dropped.name.clone(),
                candidates: added_indices.iter().map(|i| i.name.clone()).collect(),
            };
            match resolve(question, answers, ask, unanswered)? {
                Answer::Rename(to) => {
                    return Ok(Some(Rename::Index(dropped.id, added_indices[to].id)));
                }
                Answer::Drop => {
                    confirmed_indices.insert(dropped.id);
                }
            }
        }
    }

    Ok(None)
}

/// Replaces `next`'s comments with the ones `previous` recorded.
///
/// Used when `schema_comments` is disabled: migrations then leave comments
/// alone, so declaration changes must not show up in the diff. Comments follow
/// tables and columns across renames via `rename_hints`, and anything absent
/// from `previous` gets no comment.
pub(super) fn carry_comments(
    previous: &Schema,
    next: &mut Schema,
    rename_hints: &diff::RenameHints,
) {
    for table in &mut next.tables {
        table.comment = None;
        for column in &mut table.columns {
            column.comment = None;
        }
    }

    for previous_table in &previous.tables {
        let next_table_index = rename_hints
            .get_table(previous_table.id)
            .map(|id| id.0)
            .or_else(|| {
                next.tables.iter().position(|table| {
                    table.schema == previous_table.schema && table.name == previous_table.name
                })
            });
        let Some(next_table_index) = next_table_index else {
            continue;
        };
        let next_table = &mut next.tables[next_table_index];
        next_table.comment.clone_from(&previous_table.comment);

        for previous_column in &previous_table.columns {
            let next_column_index = rename_hints
                .get_column(previous_column.id)
                .filter(|id| id.table == next_table.id)
                .map(|id| id.index)
                .or_else(|| {
                    next_table
                        .columns
                        .iter()
                        .position(|column| column.name == previous_column.name)
                });
            if let Some(next_column_index) = next_column_index {
                next_table.columns[next_column_index]
                    .comment
                    .clone_from(&previous_column.comment);
            }
        }
    }
}

/// Asks at the terminal whether the missing item was really dropped or renamed
/// to one of the candidates. The selection opens on the first rename, not on
/// dropping, and dropping needs a confirmation that defaults to no.
fn ask_rename(question: &Question) -> Result<Answer> {
    let dropped = &question.missing;
    let mut options = vec![format!("  Drop \"{dropped}\" ✖")];
    options.extend(
        question
            .candidates
            .iter()
            .map(|name| format!("  Rename \"{dropped}\" → \"{name}\"")),
    );

    loop {
        let selection = Select::with_theme(&dialoguer_theme())
            .with_prompt(question.prompt())
            .items(&options)
            .default(1)
            .interact()?;

        if let Some(to) = selection.checked_sub(1) {
            return Ok(Answer::Rename(to));
        }

        let confirmed = Confirm::with_theme(&dialoguer_theme())
            .with_prompt(format!(
                "  Drop {} \"{dropped}\"? Its data is lost",
                question.kind.noun()
            ))
            .default(false)
            .interact()?;
        if confirmed {
            return Ok(Answer::Drop);
        }
    }
}

/// Writes a migration's SQL file and its snapshot, adds the history entry and
/// saves the history, numbering all three as the config says. Returns the
/// migration file's name.
///
/// This is the one place that lays a migration down on disk, shared by
/// `generate` and `new`, so a hand-written step is indistinguishable from a
/// generated one. The directories must exist.
pub(super) fn write_migration(
    project: &Project,
    history: &mut History,
    name: Option<&str>,
    sql: &str,
    snapshot: &str,
) -> Result<String> {
    let migration_prefix = match project.config.migration.prefix_style {
        crate::MigrationPrefixStyle::Sequential => {
            format!("{:04}", history.next_migration_number())
        }
        crate::MigrationPrefixStyle::Timestamp => {
            jiff::Timestamp::now().strftime("%Y%m%d_%H%M%S").to_string()
        }
    };
    let snapshot_name = format!("{migration_prefix}_snapshot.toml");
    let snapshot_path = project.snapshots_dir().join(&snapshot_name);

    let migration_name = format!("{}_{}.sql", migration_prefix, name.unwrap_or("migration"));
    let migration_path = project.migrations_dir().join(&migration_name);

    history.add_entry(HistoryEntry {
        // Some databases only supported signed 64-bit integers.
        id: rand::rng().random_range(0..i64::MAX) as u64,
        name: migration_name.clone(),
        snapshot_name: snapshot_name.clone(),
        checksum: None,
    });

    std::fs::write(&migration_path, sql)?;
    println!(
        "  {} {}",
        style("✓").green().bold(),
        style(format!("Created migration file: {}", migration_name)).dim()
    );

    std::fs::write(&snapshot_path, snapshot)?;
    println!(
        "  {} {}",
        style("✓").green().bold(),
        style(format!("Created snapshot: {}", snapshot_name)).dim()
    );

    history.save(project.history_file_path())?;
    println!(
        "  {} {}",
        style("✓").green().bold(),
        style("Updated migration history").dim()
    );

    Ok(migration_name)
}

impl GenerateCommand {
    pub(crate) fn run(self, project: &Project) -> Result<()> {
        println!();
        println!(
            "  {}",
            style("Generate Migration").cyan().bold().underlined()
        );
        println!();

        // Malformed flags fail before the package is built.
        let mut answers = Answers::parse(
            &self.rename_table,
            &self.rename_column,
            &self.rename_index,
            &self.drop_table,
            &self.drop_column,
            &self.drop_index,
        )?;

        let flavor = project.flavor(self.flavor)?;
        let mut schema = extract::extract_schema(project, flavor, self.bin.as_deref())?;

        crate::Config::create_if_missing(&project.package_root)?;

        let history_path = project.history_file_path();

        fs::create_dir_all(project.migrations_dir())?;
        fs::create_dir_all(project.snapshots_dir())?;
        fs::create_dir_all(history_path.parent().unwrap())?;

        let mut history = History::load_or_default(&history_path)?;

        let previous_snapshot = history
            .entries()
            .last()
            .map(|f| Snapshot::load(project.snapshots_dir().join(&f.snapshot_name)))
            .transpose()?;
        let previous_schema = previous_snapshot
            .map(|snapshot| snapshot.schema)
            .unwrap_or_else(Schema::default);

        let mut ask_on_terminal = ask_rename;
        let ask: Option<Ask<'_>> = if is_interactive() {
            Some(&mut ask_on_terminal)
        } else {
            None
        };
        let rename_hints = collect_rename_hints(&previous_schema, &schema, &mut answers, ask)?;
        if !project.config.migration.schema_comments {
            carry_comments(&previous_schema, &mut schema, &rename_hints);
        }
        let Some(generated) = migration::generate(
            flavor.capability(),
            &previous_schema,
            &schema,
            &rename_hints,
        ) else {
            println!(
                "  {}",
                style("The current schema matches the previous snapshot. No migration needed.")
                    .magenta()
                    .dim()
            );
            println!();
            return Ok(());
        };

        let Migration::Sql(sql) = generated.migration;
        let migration_name = write_migration(
            project,
            &mut history,
            self.name.as_deref(),
            &format!("{sql}\n"),
            &generated.snapshot.to_toml_string()?,
        )?;

        println!();
        println!(
            "  {}",
            style(format!(
                "Migration '{}' generated successfully",
                migration_name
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
    use toasty::schema::db::{Column, PrimaryKey, Table, Type};
    use toasty_core::stmt;

    fn column(index: usize, name: &str, comment: Option<&str>) -> Column {
        Column {
            id: ColumnId {
                table: TableId(0),
                index,
            },
            name: name.to_string(),
            comment: comment.map(str::to_string),
            ty: stmt::Type::String,
            storage_ty: Type::Text,
            nullable: false,
            primary_key: index == 0,
            auto_increment: false,
            versionable: false,
        }
    }

    fn schema(table_comment: Option<&str>, column_comment: Option<&str>) -> Schema {
        Schema {
            tables: vec![Table {
                id: TableId(0),
                schema: None,
                name: "users".to_string(),
                comment: table_comment.map(str::to_string),
                primary_key: PrimaryKey {
                    columns: vec![ColumnId {
                        table: TableId(0),
                        index: 0,
                    }],
                    index: IndexId {
                        table: TableId(0),
                        index: 0,
                    },
                },
                columns: vec![column(0, "id", None), column(1, "email", column_comment)],
                indices: vec![],
            }],
        }
    }

    fn comments(schema: &Schema) -> (Option<&str>, Option<&str>) {
        let table = &schema.tables[0];
        (
            table.comment.as_deref(),
            table.columns[1].comment.as_deref(),
        )
    }

    #[test]
    fn carry_comments_keeps_previous_comments() {
        let previous = schema(Some("Managed table"), Some("Managed column"));
        let mut next = schema(Some("Declared table"), Some("Declared column"));

        carry_comments(&previous, &mut next, &diff::RenameHints::new());

        assert_eq!(
            comments(&next),
            (Some("Managed table"), Some("Managed column"))
        );
    }

    #[test]
    fn carry_comments_drops_comments_previous_lacks() {
        let previous = schema(None, None);
        let mut next = schema(Some("Declared table"), Some("Declared column"));

        carry_comments(&previous, &mut next, &diff::RenameHints::new());

        assert_eq!(comments(&next), (None, None));
    }

    #[test]
    fn carry_comments_matches_tables_by_schema_and_name() {
        let two_schemas = |first: &str, second: &str| {
            let mut tables = vec![
                schema(Some(first), None).tables.remove(0),
                schema(Some(second), None).tables.remove(0),
            ];
            tables[0].schema = Some("inventory".to_string());
            tables[1].schema = Some("audit".to_string());
            tables[1].id = TableId(1);
            Schema { tables }
        };
        let previous = two_schemas("Stock", "History");
        let mut next = two_schemas("Declared", "Declared");
        // The order of the next tables says nothing about which is which.
        next.tables.swap(0, 1);

        carry_comments(&previous, &mut next, &diff::RenameHints::new());

        let comments: Vec<_> = next
            .tables
            .iter()
            .map(|table| (table.schema.as_deref(), table.comment.as_deref()))
            .collect();
        assert_eq!(
            comments,
            [
                (Some("audit"), Some("History")),
                (Some("inventory"), Some("Stock"))
            ]
        );
    }

    /// The questions about renames, answered by flags and at the terminal.
    mod rename_questions {
        use super::*;
        use crate::migrate::fixtures::{describe, schema, table};

        fn flags(
            rename_tables: &[&str],
            rename_columns: &[&str],
            rename_indices: &[&str],
            drop_tables: &[&str],
            drop_columns: &[&str],
            drop_indices: &[&str],
        ) -> Answers {
            let owned = |values: &[&str]| values.iter().map(|v| v.to_string()).collect::<Vec<_>>();
            Answers::parse(
                &owned(rename_tables),
                &owned(rename_columns),
                &owned(rename_indices),
                &owned(drop_tables),
                &owned(drop_columns),
                &owned(drop_indices),
            )
            .unwrap()
        }

        fn column_rename() -> (Schema, Schema) {
            (
                schema(vec![table(0, "users", &["email", "name"], &[])]),
                schema(vec![table(0, "users", &["mail", "name"], &[])]),
            )
        }

        fn in_schema(schema: &str, table: Table) -> Table {
            Table {
                schema: Some(schema.to_string()),
                ..table
            }
        }

        #[test]
        fn a_flag_names_a_table_in_a_schema_as_schema_dot_name() {
            let previous = schema(vec![
                in_schema("inventory", table(0, "items", &["sku"], &[])),
                in_schema("audit", table(1, "items", &["sku"], &[])),
            ]);
            let next = schema(vec![
                in_schema("inventory", table(0, "items", &["code"], &[])),
                in_schema("audit", table(1, "items", &["label"], &[])),
            ]);
            let mut answers = flags(
                &[],
                &["inventory.items.sku=code"],
                &[],
                &[],
                &["audit.items.sku"],
                &[],
            );

            let hints = collect_rename_hints(&previous, &next, &mut answers, None).unwrap();

            assert_eq!(
                describe(&previous, &next, &hints),
                [
                    "rename column inventory.items.sku to code",
                    "drop column audit.items.sku",
                    "add column audit.items.label"
                ]
            );
        }

        #[test]
        fn a_question_about_a_table_in_a_schema_names_its_schema() {
            let previous = schema(vec![in_schema("audit", table(0, "users", &[], &[]))]);
            let next = schema(vec![in_schema("audit", table(0, "accounts", &[], &[]))]);
            let mut answers = Answers::default();

            let err = collect_rename_hints(&previous, &next, &mut answers, None)
                .err()
                .unwrap()
                .to_string();

            assert!(
                err.contains(
                    "--rename-table audit.users=audit.accounts, or --drop-table audit.users"
                ),
                "{err}"
            );
        }

        /// `a.b` spells both the table `b` in the schema `a` and a table named
        /// `a.b`, so a flag with that value could mean either.
        #[test]
        fn a_flag_that_could_mean_two_tables_is_an_error() {
            let two = || {
                schema(vec![
                    in_schema("a", table(0, "b", &["email"], &["by_email"])),
                    table(1, "a.b", &["email"], &["by_email"]),
                ])
            };
            let one = schema(vec![table(0, "users", &["email"], &[])]);

            for (previous, next, mut answers) in [
                (two(), one.clone(), flags(&[], &[], &[], &["a.b"], &[], &[])),
                (
                    two(),
                    one.clone(),
                    flags(&["a.b=users"], &[], &[], &[], &[], &[]),
                ),
                (
                    two(),
                    one.clone(),
                    flags(&[], &["a.b.email=mail"], &[], &[], &[], &[]),
                ),
                (
                    two(),
                    one.clone(),
                    flags(&[], &[], &[], &[], &["a.b.email"], &[]),
                ),
                (
                    two(),
                    one.clone(),
                    flags(&[], &[], &[], &[], &[], &["a.b.by_email"]),
                ),
                // The new name of a renamed table.
                (
                    one.clone(),
                    two(),
                    flags(&["users=a.b"], &[], &[], &[], &[], &[]),
                ),
            ] {
                let err = collect_rename_hints(&previous, &next, &mut answers, None)
                    .err()
                    .unwrap()
                    .to_string();

                assert!(
                    err.contains("could mean the table \"b\" in schema \"a\" or the table \"a.b\""),
                    "{err}"
                );
            }
        }

        #[test]
        fn a_rename_flag_renames_a_column_without_a_terminal() {
            let (previous, next) = column_rename();
            let mut answers = flags(&[], &["users.email=mail"], &[], &[], &[], &[]);

            let hints = collect_rename_hints(&previous, &next, &mut answers, None).unwrap();

            assert_eq!(
                describe(&previous, &next, &hints),
                ["rename column users.email to mail"]
            );
        }

        #[test]
        fn a_drop_flag_drops_a_column_without_a_terminal() {
            let (previous, next) = column_rename();
            let mut answers = flags(&[], &[], &[], &[], &["users.email"], &[]);

            let hints = collect_rename_hints(&previous, &next, &mut answers, None).unwrap();

            assert_eq!(
                describe(&previous, &next, &hints),
                ["drop column users.email", "add column users.mail"]
            );
        }

        #[test]
        fn a_rename_flag_renames_a_table_without_a_terminal() {
            let previous = schema(vec![table(0, "users", &["email"], &[])]);
            let next = schema(vec![table(0, "accounts", &["email"], &[])]);
            // The primary key's index is named after the table, so it is a question too.
            let mut answers = flags(
                &["users=accounts"],
                &[],
                &["users.index_users_by_id=index_accounts_by_id"],
                &[],
                &[],
                &[],
            );

            let hints = collect_rename_hints(&previous, &next, &mut answers, None).unwrap();

            assert_eq!(
                describe(&previous, &next, &hints),
                [
                    "rename table users to accounts",
                    "rename index users.index_users_by_id to index_accounts_by_id"
                ]
            );
        }

        #[test]
        fn a_rename_flag_renames_an_index_without_a_terminal() {
            let previous = schema(vec![table(0, "users", &["email"], &["by_email"])]);
            let next = schema(vec![table(0, "users", &["email"], &["by_mail"])]);
            let mut answers = flags(&[], &[], &["users.by_email=by_mail"], &[], &[], &[]);

            let hints = collect_rename_hints(&previous, &next, &mut answers, None).unwrap();

            assert_eq!(
                describe(&previous, &next, &hints),
                ["rename index users.by_email to by_mail"]
            );
        }

        #[test]
        fn a_missing_answer_without_a_terminal_is_an_error_that_names_the_flags() {
            let previous = schema(vec![
                table(0, "users", &["email", "name"], &[]),
                table(1, "orders", &["total"], &[]),
            ]);
            let next = schema(vec![
                table(0, "users", &["mail", "name"], &[]),
                table(1, "orders", &["sum"], &[]),
            ]);
            let mut answers = flags(&[], &["users.email=mail"], &[], &[], &[], &[]);

            let err = collect_rename_hints(&previous, &next, &mut answers, None)
                .err()
                .unwrap()
                .to_string();

            assert!(err.contains("without a terminal"), "{err}");
            assert!(!err.contains("users.email"), "{err}");
            assert!(
                err.contains("--rename-column orders.total=sum, or --drop-column orders.total"),
                "{err}"
            );
        }

        #[test]
        fn a_flag_that_names_nothing_without_a_terminal_is_an_error() {
            let (previous, next) = column_rename();
            let mut answers = flags(
                &[],
                &["users.email=mail", "users.ghost=mail"],
                &[],
                &[],
                &[],
                &[],
            );

            let err = collect_rename_hints(&previous, &next, &mut answers, None)
                .err()
                .unwrap()
                .to_string();

            assert!(err.contains("--rename-column users.ghost=mail"), "{err}");
            assert!(!err.contains("--rename-column users.email=mail"), "{err}");
        }

        #[test]
        fn a_misspelled_flag_is_reported_with_the_question_it_was_meant_for() {
            let (previous, next) = column_rename();
            let mut answers = flags(&[], &["users.emial=mail"], &[], &[], &[], &[]);

            let err = collect_rename_hints(&previous, &next, &mut answers, None)
                .err()
                .unwrap()
                .to_string();

            assert!(err.contains("--rename-column users.email=mail"), "{err}");
            assert!(err.contains("--rename-column users.emial=mail"), "{err}");
        }

        #[test]
        fn a_rename_flag_for_a_name_that_is_not_new_is_an_error() {
            let (previous, next) = column_rename();
            let mut answers = flags(&[], &["users.email=nope"], &[], &[], &[], &[]);

            let err = collect_rename_hints(&previous, &next, &mut answers, None)
                .err()
                .unwrap()
                .to_string();

            assert!(err.contains("--rename-column users.email=nope"), "{err}");
        }

        #[test]
        fn the_terminal_is_asked_only_what_the_flags_leave_open() {
            let previous = schema(vec![table(0, "users", &["email", "name"], &[])]);
            let next = schema(vec![table(0, "users", &["mail", "label"], &[])]);
            let mut answers = flags(&[], &["users.email=mail"], &[], &[], &[], &[]);
            let mut asked = Vec::new();
            let mut ask = |question: &Question| {
                asked.push(question.missing.clone());
                Ok(Answer::Rename(0))
            };

            let hints =
                collect_rename_hints(&previous, &next, &mut answers, Some(&mut ask)).unwrap();

            assert_eq!(asked, ["name"]);
            assert_eq!(
                describe(&previous, &next, &hints),
                [
                    "rename column users.email to mail",
                    "rename column users.name to label"
                ]
            );
        }

        #[test]
        fn a_failed_prompt_is_an_error_that_names_the_flags() {
            let (previous, next) = column_rename();
            let mut answers = Answers::default();
            let mut ask = |_: &Question| Err(anyhow::anyhow!("unexpected end of input"));

            let err = format!(
                "{:#}",
                collect_rename_hints(&previous, &next, &mut answers, Some(&mut ask))
                    .err()
                    .unwrap()
            );

            assert!(err.contains("--drop-column users.email"), "{err}");
            assert!(err.contains("unexpected end of input"), "{err}");
        }

        #[test]
        fn no_questions_need_no_answers_and_no_terminal() {
            let both = schema(vec![table(0, "users", &["email"], &["by_email"])]);
            let mut answers = Answers::default();

            let hints = collect_rename_hints(&both, &both, &mut answers, None).unwrap();

            assert!(describe(&both, &both, &hints).is_empty());
        }
    }
}

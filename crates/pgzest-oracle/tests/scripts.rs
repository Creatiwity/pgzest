//! `:script` oracle: pgzest's verdict on a script (it leaves the schema as
//! it found it, changes it, or is rejected) against PostgreSQL's.
//!
//! - without a database: each case's verdict is the expected one;
//! - with PostgreSQL (`make oracle`): the schema, then the script, are
//!   applied to an empty database, the script as the runtime sends it (one
//!   simple-query message, one implicit transaction); PostgreSQL rejects it,
//!   or its catalog is compared to that of the schema alone.

use std::path::Path;

use pgzest_catalog::ProjectCatalog;
use pgzest_catalog::project::{ProjectBuilder, parse_source};
use pgzest_schema::FileRole;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The schema is left as found.
    Kept,
    /// The script runs, the schema is different afterwards.
    Changed,
    /// PostgreSQL rejects a statement: the transaction is rolled back.
    Rejected,
}

const SCHEMA: &str = "
CREATE TABLE etablissement (
    siret TEXT PRIMARY KEY,
    siren TEXT NOT NULL,
    nom TEXT
);
CREATE INDEX etablissement_siren_idx ON etablissement (siren);
CREATE TABLE suivi (siret TEXT REFERENCES etablissement, note TEXT);
CREATE TABLE compteur (id BIGSERIAL PRIMARY KEY, n INT);
CREATE TABLE stock (siren TEXT PRIMARY KEY);
CREATE MATERIALIZED VIEW stock_stats AS SELECT count(*) AS n FROM stock;
";

/// Renames of a swap: `etablissement` replaced by `etablissement_next`.
const SWAP: &str = "
CREATE TABLE etablissement_next (LIKE etablissement INCLUDING ALL);
INSERT INTO etablissement_next SELECT * FROM etablissement;
ALTER TABLE suivi DROP CONSTRAINT suivi_siret_fkey;
ALTER TABLE etablissement RENAME TO etablissement_old;
ALTER INDEX etablissement_pkey RENAME TO etablissement_old_pkey;
ALTER INDEX etablissement_siren_idx RENAME TO etablissement_old_siren_idx;
ALTER TABLE etablissement_next RENAME TO etablissement;
ALTER INDEX etablissement_next_pkey RENAME TO etablissement_pkey;
ALTER INDEX etablissement_next_siren_idx RENAME TO etablissement_siren_idx;
ALTER TABLE suivi ADD CONSTRAINT suivi_siret_fkey FOREIGN KEY (siret) REFERENCES etablissement;
DROP TABLE etablissement_old;
ANALYZE etablissement;
";

fn cases() -> Vec<(&'static str, String, Verdict)> {
    use Verdict::*;
    vec![
        ("swap", SWAP.to_string(), Kept),
        (
            "swap_indexes_forgotten",
            SWAP.lines()
                .filter(|l| !l.starts_with("ALTER INDEX"))
                .collect::<Vec<_>>()
                .join("\n"),
            Changed,
        ),
        (
            "swap_foreign_key_kept",
            SWAP.lines()
                .filter(|l| !l.contains("suivi_siret_fkey"))
                .collect::<Vec<_>>()
                .join("\n"),
            Rejected,
        ),
        (
            "rename_only",
            "ALTER TABLE etablissement RENAME TO etablissement_old;\n\
             ALTER TABLE etablissement_old RENAME TO etablissement;"
                .into(),
            Kept,
        ),
        (
            "renamed_index_left",
            "ALTER INDEX etablissement_siren_idx RENAME TO by_siren;".into(),
            Changed,
        ),
        (
            "staging_in_a_temporary_table",
            "CREATE TEMP TABLE staging (siret TEXT, siren TEXT);\n\
             INSERT INTO staging VALUES ('1', '2');\n\
             INSERT INTO etablissement SELECT siret, siren FROM staging;\n\
             ANALYZE etablissement;"
                .into(),
            Kept,
        ),
        (
            "view_blocks_the_drop",
            "CREATE TABLE stock_next (LIKE stock INCLUDING ALL);\n\
             ALTER TABLE stock RENAME TO stock_old;\n\
             ALTER INDEX stock_pkey RENAME TO stock_old_pkey;\n\
             ALTER TABLE stock_next RENAME TO stock;\n\
             ALTER INDEX stock_next_pkey RENAME TO stock_pkey;\n\
             DROP TABLE stock_old;"
                .into(),
            Rejected,
        ),
        (
            "view_dropped_and_recreated",
            "CREATE TABLE stock_next (LIKE stock INCLUDING ALL);\n\
             ALTER TABLE stock RENAME TO stock_old;\n\
             ALTER INDEX stock_pkey RENAME TO stock_old_pkey;\n\
             ALTER TABLE stock_next RENAME TO stock;\n\
             ALTER INDEX stock_next_pkey RENAME TO stock_pkey;\n\
             DROP TABLE stock_old CASCADE;\n\
             CREATE MATERIALIZED VIEW stock_stats AS SELECT count(*) AS n FROM stock;\n\
             REFRESH MATERIALIZED VIEW stock_stats;"
                .into(),
            Kept,
        ),
        (
            "sequence_shared_by_like",
            // `LIKE … INCLUDING ALL` copies the default, which keeps using
            // the sequence owned by the old table: dropping it is refused.
            "CREATE TABLE compteur_next (LIKE compteur INCLUDING ALL);\n\
             ALTER TABLE compteur RENAME TO compteur_old;\n\
             ALTER INDEX compteur_pkey RENAME TO compteur_old_pkey;\n\
             ALTER TABLE compteur_next RENAME TO compteur;\n\
             ALTER INDEX compteur_next_pkey RENAME TO compteur_pkey;\n\
             DROP TABLE compteur_old;"
                .into(),
            Rejected,
        ),
        (
            "missing_column",
            "INSERT INTO etablissement (siret, nope) VALUES ('1', '2');".into(),
            Rejected,
        ),
    ]
}

fn catalog() -> ProjectCatalog {
    let macros = pgzest_expand::MacroSet::builtin();
    let mut b = ProjectBuilder::new()
        .with_typer(Some(pgzest_sema::ViewTyper::shared()))
        .with_checker(Some(pgzest_sema::check::SemaChecker::shared()));
    let parsed = parse_source(SCHEMA, 0, &macros);
    b.add_file(
        Path::new("schema.sql"),
        SCHEMA,
        &FileRole::Schema,
        parsed.as_ref(),
    );
    b.finish()
}

/// pgzest's verdict, and its diagnostics.
fn ours(catalog: &ProjectCatalog, script: &str) -> (Verdict, Vec<String>) {
    let file = pgzest_query::parse_query_file(&format!("-- name: s :script\n{script}\n"));
    assert!(file.diagnostics.is_empty(), "{:?}", file.diagnostics);
    match pgzest_query::describe_named(catalog, &file.queries[0]) {
        Ok(_) => (Verdict::Kept, Vec::new()),
        Err(ds) => {
            let messages: Vec<String> = ds
                .iter()
                .map(|d| format!("[{}] {}", d.code, d.message))
                .collect();
            let changed = ds
                .iter()
                .all(|d| d.code == pgzest_diagnostics::codes::SCRIPT_CHANGES_SCHEMA);
            (
                if changed {
                    Verdict::Changed
                } else {
                    Verdict::Rejected
                },
                messages,
            )
        }
    }
}

#[test]
fn verdicts_without_a_database() {
    let catalog = catalog();
    let mut wrong = Vec::new();
    for (name, script, expected) in cases() {
        let (got, messages) = ours(&catalog, &script);
        if got != expected {
            wrong.push(format!(
                "{name}: {got:?}, expected {expected:?} {messages:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[tokio::test]
#[ignore = "requires PostgreSQL: make oracle"]
async fn verdicts_agree_with_postgresql() {
    let url = std::env::var(pgzest_oracle::URL_ENV).expect("PGZEST_ORACLE_URL");
    let mut wrong = Vec::new();
    for (name, script, expected) in cases() {
        let applied = pgzest_oracle::schema::compare(
            &url,
            &format!("script_{name}"),
            &[
                ("schema".into(), SCHEMA.to_string()),
                ("script".into(), script.clone()),
            ],
            SCHEMA,
        )
        .await;
        let (pg, detail) = match applied {
            Err(e) if e.starts_with("script rejected") => (Verdict::Rejected, e),
            Err(e) => panic!("{name}: {e}"),
            Ok(cmp) if cmp.is_identical() => (Verdict::Kept, String::new()),
            Ok(cmp) => (
                Verdict::Changed,
                format!("{:?} / {:?}", cmp.only_migrations, cmp.only_schema),
            ),
        };
        if pg != expected {
            wrong.push(format!(
                "{name}: PostgreSQL says {pg:?}, the case expects {expected:?} ({detail})"
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

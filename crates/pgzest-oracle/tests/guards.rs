//! Decision 0004 on PostgreSQL: a `WHERE` block sent as a guard costs
//! nothing when absent. The guarded SQL pgzest generates is explained
//! through the runtime's protocol (an unnamed statement, values bound): an
//! absent filter leaves no trace in the plan, a provided one uses its index.

use pgzest_catalog::ProjectCatalog;
use tokio_postgres::types::{ToSql, Type};

const SCHEMA: &str = "
CREATE TABLE etab (siret TEXT PRIMARY KEY, naf TEXT, ville TEXT, etat TEXT NOT NULL);
CREATE INDEX etab_naf ON etab (naf);
CREATE INDEX etab_ville ON etab (ville);
";

const QUERY: &str = "-- name: search :many
SELECT count(*) AS n FROM etab
WHERE etat = 'A'
[[ AND naf = ANY($naf) ]]
[[ AND ville = $ville ]]
";

#[tokio::test]
#[ignore = "requires PostgreSQL: make oracle"]
async fn absent_guards_leave_no_trace_in_the_plan() {
    let catalog = ProjectCatalog::from_sql(SCHEMA).expect("schema");
    let file = pgzest_query::parse_query_file(QUERY);
    let d = pgzest_query::describe_named(&catalog, &file.queries[0]).expect("described");
    assert_eq!(d.dynamic.as_ref().unwrap().variants.len(), 1);

    let url = std::env::var(pgzest_oracle::URL_ENV).expect("PGZEST_ORACLE_URL");
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connection");
    tokio::spawn(conn);
    let schema = format!("pgzest_guards_{}", std::process::id());
    client
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; SET search_path = {schema};
             {SCHEMA}
             INSERT INTO etab SELECT g::text, (g % 700)::text, (g % 3000)::text, 'A' FROM generate_series(1, 100000) g;
             ANALYZE etab;"
        ))
        .await
        .expect("data");

    let plan = |naf: Option<Vec<String>>, ville: Option<String>| {
        let client = &client;
        let sql = format!("EXPLAIN (COSTS OFF) {}", d.sql);
        async move {
            let params: [(&(dyn ToSql + Sync), Type); 2] =
                [(&naf, Type::TEXT_ARRAY), (&ville, Type::TEXT)];
            client
                .query_typed(&sql, &params)
                .await
                .expect("explain")
                .iter()
                .map(|r| r.get::<_, String>(0))
                .collect::<Vec<_>>()
                .join("\n")
        }
    };
    let none = plan(None, None).await;
    assert!(
        !none.contains("naf") && !none.contains("ville") && !none.contains("IS NULL"),
        "{none}"
    );
    let naf = plan(Some(vec!["42".into()]), None).await;
    assert!(naf.contains("etab_naf"), "{naf}");
    assert!(!naf.contains("ville"), "{naf}");
    let ville = plan(None, Some("7".into())).await;
    assert!(ville.contains("etab_ville"), "{ville}");

    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .expect("cleanup");
}

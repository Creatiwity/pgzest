//! `tracing` feature: one client span per call, with the OpenTelemetry
//! database attributes, on PostgreSQL.

#![cfg(feature = "tracing")]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use pgzest_runtime::{Query, execute, fetch_all, fetch_one};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// A span: its name and its fields.
type Seen = (String, BTreeMap<String, String>);

/// Spans seen, in creation order.
#[derive(Clone, Default)]
struct Spans(Arc<Mutex<Vec<Seen>>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_string(), format!("{value:?}"));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
}

impl Subscriber for Spans {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        let mut fields = BTreeMap::new();
        attrs.record(&mut Fields(&mut fields));
        let mut spans = self.0.lock().unwrap();
        spans.push((attrs.metadata().name().to_string(), fields));
        Id::from_u64(spans.len() as u64)
    }
    fn record(&self, span: &Id, values: &Record<'_>) {
        let mut spans = self.0.lock().unwrap();
        let (_, fields) = &mut spans[span.into_u64() as usize - 1];
        values.record(&mut Fields(fields));
    }
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, _: &Event<'_>) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

const ONE: Query = Query {
    name: "one",
    sql: "SELECT 1::int4 AS n",
    param_oids: Some(&[]),
};
const SERIES: Query = Query {
    name: "series",
    sql: "SELECT generate_series(1, $1)",
    param_oids: Some(&[23]),
};
const MISSING: Query = Query {
    name: "missing_table",
    sql: "DELETE FROM no_such_table",
    param_oids: Some(&[]),
};

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires PostgreSQL: make oracle"]
async fn each_call_is_a_client_span() {
    let url = std::env::var("PGZEST_ORACLE_URL").expect("PGZEST_ORACLE_URL");
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connection");
    tokio::spawn(conn);
    let spans = Spans::default();
    let _guard = tracing::subscriber::set_default(spans.clone());

    let n: i32 = fetch_one(&client, &ONE, &[], |r| r.try_get(0))
        .await
        .expect("one");
    assert_eq!(n, 1);
    let rows: Vec<i32> = fetch_all(&client, &SERIES, &[&3i32], |r| r.try_get(0))
        .await
        .expect("series");
    assert_eq!(rows.len(), 3);
    let err = execute(&client, &MISSING, &[]).await.expect_err("missing");
    assert_eq!(err.kind(), "42P01");

    let spans = spans.0.lock().unwrap().clone();
    let by_name = |name: &str| {
        spans
            .iter()
            .find(|(_, f)| f.get("otel.name").map(String::as_str) == Some(name))
            .map(|(_, f)| f.clone())
            .unwrap_or_else(|| panic!("span {name}: {spans:?}"))
    };
    let one = by_name("one");
    assert_eq!(one["otel.kind"], "client");
    assert_eq!(one["db.system.name"], "postgresql");
    assert_eq!(one["db.query.summary"], "one");
    assert_eq!(one["db.query.text"], "SELECT 1::int4 AS n");
    assert_eq!(one["db.response.returned_rows"], "1");
    assert!(!one.contains_key("error.type"), "{one:?}");
    // Parameters are not in the span: the text is the static SQL.
    let series = by_name("series");
    assert_eq!(series["db.query.text"], "SELECT generate_series(1, $1)");
    assert_eq!(series["db.response.returned_rows"], "3");
    let missing = by_name("missing_table");
    assert_eq!(missing["error.type"], "42P01");
    assert_eq!(missing["db.response.status_code"], "42P01");
    assert_eq!(missing["otel.status_code"], "ERROR");
    assert!(spans.iter().all(|(name, _)| name == "pgzest.query"));
}

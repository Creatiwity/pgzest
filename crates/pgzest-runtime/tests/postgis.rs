//! `postgis` feature against a real PostGIS: values written and read back
//! through the server's binary format, as the generated code does.
//!
//! `PGZEST_POSTGIS_URL`: a PostgreSQL with PostGIS available, e.g.
//! `docker run -e POSTGRES_PASSWORD=pgzest -p 54319:5432 postgis/postgis:18-3.6`.

#![cfg(feature = "postgis")]

use pgzest_runtime::postgis::Spatial;
use pgzest_runtime::postgis::geo_types::{
    Geometry, LineString, MultiPolygon, Point, Polygon, line_string, point, polygon,
};
use pgzest_runtime::{Query, execute, fetch_all, fetch_one};

const SETUP: &str = "
CREATE EXTENSION IF NOT EXISTS postgis;
DROP TABLE IF EXISTS pgzest_lieu;
CREATE TABLE pgzest_lieu (
    id INT PRIMARY KEY,
    position geography(Point, 4326) NOT NULL,
    zone geometry(MultiPolygon, 2154),
    trace geometry
);";

const INSERT: Query = Query {
    name: "insert_lieu",
    sql: "INSERT INTO pgzest_lieu (id, position, zone, trace) VALUES ($1, $2, $3, $4)",
    // Extension types: no fixed OID, the server types the statement.
    param_oids: None,
};
const ALL: Query = Query {
    name: "lieux",
    sql: "SELECT id, position, zone, trace FROM pgzest_lieu ORDER BY id",
    param_oids: None,
};
const AS_TEXT: Query = Query {
    name: "as_text",
    sql: "SELECT ST_AsEWKT(position) || ' ' || coalesce(ST_AsEWKT(zone), '') FROM pgzest_lieu WHERE id = 1",
    param_oids: Some(&[]),
};
const NEAR: Query = Query {
    name: "near",
    sql: "SELECT id FROM pgzest_lieu WHERE ST_DWithin(position, $1, 1000) ORDER BY id",
    param_oids: None,
};
const POINT_Z: Query = Query {
    name: "point_z",
    sql: "SELECT 'SRID=4326;POINT Z (1 2 3)'::geometry",
    param_oids: Some(&[]),
};

type Row = (
    i32,
    Spatial<Point<f64>>,
    Option<Spatial<MultiPolygon<f64>>>,
    Option<Spatial<Geometry<f64>>>,
);

#[tokio::test]
#[ignore = "requires PostGIS: PGZEST_POSTGIS_URL"]
async fn values_round_trip_through_postgis() {
    let url = std::env::var("PGZEST_POSTGIS_URL").expect("PGZEST_POSTGIS_URL");
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connection");
    tokio::spawn(conn);
    client.batch_execute(SETUP).await.expect("setup");

    let nantes = point!(x: -1.5536, y: 47.2184);
    let square: Polygon<f64> =
        polygon![(x: 0., y: 0.), (x: 10., y: 0.), (x: 10., y: 10.), (x: 0., y: 0.)];
    let zone = Spatial::with_srid(MultiPolygon(vec![square]), 2154);
    let trace: Spatial<Geometry<f64>> = Spatial::new(Geometry::LineString(
        line_string![(x: 0., y: 0.), (x: 1., y: 1.)],
    ));
    // A geography without SRID takes 4326.
    let position = Spatial::new(nantes);
    let n = execute(&client, &INSERT, &[&1i32, &position, &zone, &trace])
        .await
        .expect("insert");
    assert_eq!(n, 1);
    let far = Spatial::new(point!(x: 2.35, y: 48.85));
    execute(
        &client,
        &INSERT,
        &[
            &2i32,
            &far,
            &None::<Spatial<MultiPolygon<f64>>>,
            &None::<Spatial<Geometry<f64>>>,
        ],
    )
    .await
    .expect("insert 2");

    let rows: Vec<Row> = fetch_all(&client, &ALL, &[], |r| {
        Ok((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?, r.try_get(3)?))
    })
    .await
    .expect("select");
    assert_eq!(rows[0].1, Spatial::with_srid(nantes, 4326));
    assert_eq!(rows[0].2.as_ref(), Some(&zone));
    assert_eq!(
        rows[0].3.as_ref().map(|t| &t.geometry),
        Some(&trace.geometry)
    );
    assert_eq!(rows[1].2, None);

    // What PostGIS made of the values.
    let text: String = fetch_one(&client, &AS_TEXT, &[], |r| r.try_get(0))
        .await
        .expect("as text");
    assert_eq!(
        text,
        "SRID=4326;POINT(-1.5536 47.2184) SRID=2154;MULTIPOLYGON(((0 0,10 0,10 10,0 0)))"
    );

    // A parameter in a function call.
    let probe: Spatial<Geometry<f64>> = Spatial::new(Geometry::Point(point!(x: -1.554, y: 47.218)));
    let near: Vec<i32> = fetch_all(&client, &NEAR, &[&probe], |r| r.try_get(0))
        .await
        .expect("near");
    assert_eq!(near, [1]);

    // Z coordinates: refused, never dropped.
    let err = fetch_one(&client, &POINT_Z, &[], |r| {
        r.try_get::<_, Spatial<Geometry<f64>>>(0)
    })
    .await
    .expect_err("Z refused");
    assert!(err.to_string().contains("Z or M"), "{err}");

    // A line is not a point.
    let err = fetch_one(&client, &AS_LINE, &[], |r| {
        r.try_get::<_, Spatial<LineString<f64>>>(0)
    })
    .await
    .expect_err("type checked");
    assert!(err.to_string().contains("a Point where"), "{err}");

    client
        .batch_execute("DROP TABLE pgzest_lieu")
        .await
        .expect("cleanup");
}

const AS_LINE: Query = Query {
    name: "as_line",
    sql: "SELECT position::geometry FROM pgzest_lieu WHERE id = 1",
    param_oids: Some(&[]),
};

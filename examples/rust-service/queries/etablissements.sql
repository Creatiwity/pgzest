-- name: load_staging
COPY etablissements_staging (@etablissement_columns) FROM STDIN (FORMAT binary);

-- name: load_staging_csv
COPY etablissements_staging FROM STDIN (FORMAT csv, HEADER true);

-- name: swap_from_staging
INSERT INTO etablissements (@etablissement_columns)
SELECT @etablissement_columns FROM etablissements_staging
ON CONFLICT (siret) DO UPDATE
SET (@etablissement_columns) = ROW(@etablissement_columns(excluded));

-- name: upsert_etablissements
-- Batch upsert, one array per column: an element feeding a nullable
-- column may be NULL (`&[Option<i32>]`), the others may not.
INSERT INTO etablissements (@etablissement_columns)
SELECT * FROM unnest($sirets::char(14)[], $noms::text[], $effectifs::int[], $ouverts::date[])
ON CONFLICT (siret) DO UPDATE
SET (@etablissement_columns) = ROW(@etablissement_columns(excluded));

-- name: patch_etablissement :none
-- Changes only what is provided; `Some(None)` sets a column to NULL.
UPDATE etablissements SET nom = nom
[[ , effectif = $effectif ]]
[[ , ouvert = $ouvert ]]
WHERE siret = $siret;

-- name: etablissement_by_siret :optional
SELECT nom, effectif, ouvert FROM etablissements WHERE siret = $siret;

-- name: clear_staging
DELETE FROM etablissements_staging;

-- name: replace_from_staging :script
-- Replaces the whole table by the staging rows in one transaction: a new
-- table is filled, then swapped in under the names of the old one, indexes
-- included. pgzest checks each step and that the schema ends as it began.
CREATE TABLE etablissements_next (LIKE etablissements INCLUDING ALL);
INSERT INTO etablissements_next SELECT * FROM etablissements_staging;
ALTER TABLE etablissements RENAME TO etablissements_old;
ALTER INDEX etablissements_pkey RENAME TO etablissements_old_pkey;
ALTER INDEX etablissements_search RENAME TO etablissements_old_search;
ALTER TABLE etablissements_next RENAME TO etablissements;
ALTER INDEX etablissements_next_pkey RENAME TO etablissements_pkey;
ALTER INDEX etablissements_next_to_tsvector_idx RENAME TO etablissements_search;
DROP TABLE etablissements_old;
ANALYZE etablissements;

-- name: count_etablissements
SELECT count(*) AS n FROM etablissements;

-- name: search_etablissements :many
-- Full-text search, served by the `etablissements_search` index.
SELECT e.siret, e.nom
FROM etablissements e
WHERE @etablissement_search(e) @@ plainto_tsquery('french', $q)
ORDER BY e.siret;

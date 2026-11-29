---
title: "Named queries"
description: "The query file format: headers, parameters, cardinality, variants, fragments."
---

The format is stable: changes are additive. Reference implementation:
`crates/pgzest-query`.

A named query is a SQL statement, written in a `.sql` file of the
`[queries] directory` (see [`pgzest.toml`](../config/)), preceded by a
header that gives it a name. It is the unit from which typed calls are
generated: one function per query, one parameter struct, one row struct
(Rust today, TypeScript next).

`pgzest check` and the editor check the format of these files, each query
against the schema, and anything that would prevent describing it (untyped
parameter, contradicted cardinality). `pgzest describe` produces the
descriptors; their use in Rust is described in
[Typed queries in Rust](../../languages/rust/).

## Example

```sql
-- queries/pages.sql
-- Comments before the first header document the file.

-- name: page_by_id :optional
-- A page by its identifier.
SELECT id, title, creation_date
FROM pages
WHERE id = $id;

-- name: list_recent
SELECT id, title
FROM pages
ORDER BY creation_date DESC
LIMIT $limit;

-- name: rename_page :one
UPDATE pages
SET title = $title
WHERE id = $id
RETURNING id, title;
```

## Grammar

```
file         := preamble? query*
preamble     := (comment | blank line)*
query        := header doc* statement
header       := "-- name:" name cardinality? reference? END_OF_LINE  (at start of line)
name         := [a-z_][a-z0-9_]*
cardinality  := ":one" | ":optional" | ":many" | ":none" | ":script"
reference    := "->" (module "::")* name
doc          := "--" text END_OF_LINE                         (before the statement)
statement    := a single SQL statement, optional trailing ";"
                (several, separated by ";", for ":script")
```

### Header

- Starts the line: `-- name:` at the end of a line of code is not a header
  (and it is an error, so that it is not silently lost).
- Whitespace around `name:` is free; `-- name: x` is the canonical form.
- A `-- name:` inside a string or a `$$…$$` body is never a header: the
  splitting relies on the SQL tokenizer, not on lines.

### Name

- ASCII `snake_case`: `[a-z_][a-z0-9_]*`. Usable as-is as a Rust
  identifier, losslessly convertible to `camelCase` for TypeScript.
- Unique within the file. The **module** is the file's path relative to its
  query directory, without extension: `queries/admin/pages.sql` →
  `admin::pages` in Rust (`queries::admin::pages::page_by_id`). Two files
  can therefore define the same name. Each segment must be a valid Rust
  module name (snake_case).

### Cardinality

Number of rows returned:

| Marker | Meaning | Generated call |
|---|---|---|
| `:one` | exactly one row | `fetch_one` → `Row` |
| `:optional` | zero or one row | `fetch_optional` → `Option<Row>` |
| `:many` | zero, one or more | `fetch_all` / stream → `Vec<Row>` |
| `:none` | no row (no `RETURNING`) | `execute` → number of affected rows |
| `:script` | several statements, no row ([scripts](#scripts)) | `execute_script` → `()` |

The marker is **optional**: cardinality is inferred (equality on a unique
key → `:optional`, etc.):

- without a marker, the inference is authoritative;
- with a marker, it is checked against the inference: it can **tighten** a
  cautious inference (`:one` where the analysis sees `:optional`, when the
  caller knows a row exists) but not contradict it (`:none` on a `SELECT`
  is an error).

### Documentation

The `--` lines between the header and the statement are the query's
documentation, carried over into the generated code.

### Statement

- **A single** statement per query (a [`:script`](#scripts) aside); the
  trailing `;` is optional.
- Any SQL outside a query (before the first header, or a second statement
  under the same header) is an error.
- Besides `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `CALL` and
  `COPY … FROM STDIN`, a query can be `ANALYZE`, `VACUUM`, `TRUNCATE` or
  `REFRESH MATERIALIZED VIEW`: checked against the schema, without
  parameters (PostgreSQL binds none there), `:none`.
- A statement changing the schema (`CREATE`, `ALTER`, `DROP`) is not a
  query: the schema lives in the schema files and migrations. To change it
  for a while and put it back (a table swap, a staging table), write a
  [`:script`](#scripts).
- A query file is a `.sql`. It can insert the project's **fragments**
  (`@name`, see below); statement macros (`@function`…) have no place
  there.

## Variant queries

When the plan must depend on which filters are present, or the ordering
varies, use conditional blocks and choices:

```sql
-- name: orders_page :many
SELECT o.id, o.status, o.placed_at
FROM orders o
WHERE o.restaurant_id = $restaurant
[[ AND o.status = $status ]]
[[ AND o.placed_at >= $since ]]
ORDER BY {{ sort: recent = o.placed_at DESC NULLS LAST, o.id DESC | oldest = o.id }}
LIMIT $limit;
```

- `[[ … ]]`: included if its parameter is provided (`Option<T>` in Rust).
  A block depends on **a single** parameter, used only in blocks, without
  `?`; a two-value filter is written as two blocks. A block assigning its
  parameter to a nullable column is a partial update:
  `UPDATE t SET at = now() [[ , note = $note ]]` takes `Option<Option<T>>`,
  `None` leaving `note` alone and `Some(None)` setting it to NULL.
- `{{ name: a = … | b = … }}`: a choice, a Rust enum
  (`OrdersPageSort::Recent`). An alternative contains no parameter.
  A choice may stand where an identifier is expected: it is how one query
  is written for several tables
  (`FROM {{ t: current = stock | next = stock_next }}`); a fragment only
  substitutes qualifiers, never a table name.
- A choice may be repeated under the same name, with the same option
  names in the same order: every occurrence takes the option chosen, each
  with its own text (`{{ t: a = stock | b = sales }}` then
  `{{ t: a = stock_next | b = sales_next }}`).
- A block that is a whole conjunct of a `WHERE` or `HAVING` (at any
  level, a subquery's included) is a **guard**, not a variant: it is sent
  as `AND ($n::type IS NULL OR (predicate))`, in every variant. PostgreSQL
  plans each execution with its values and folds an absent guard away, so
  the plan is the one the variant would have had, from one text checked
  once ([decision 0004](https://github.com/Creatiwity/pgzest/blob/main/docs/decisions/0004-where-blocks.md)).
  A search with twenty optional filters is one query.
- Any other block (in a `JOIN`, the projection, `ORDER BY`, under an
  `OR`), and each choice, makes **variants**: each combination is described
  at compile time (at most 256); all must return the same columns. An
  error in a variant is reported at its position, with the variant as a
  note.
- At run time, the generated function picks the variant with an
  exhaustive `match`; no SQL is composed.
- `[[` inside an array constructor (`ARRAY[[1, 2], [3, 4]]`) does not
  open a block: SQL writes `[[` nowhere else (there is no `x[[…]]`
  subscript). Nothing is recognized inside a string or a comment. No
  block inside a block, nor a choice inside a block.

## Scripts

A `:script` runs several statements as **one transaction** and returns
nothing. It is for what changes the schema for a while and puts it back:
swapping a table rebuilt aside, a staging table, indexes dropped then
rebuilt around a load.

```sql
-- name: replace_stock :script
CREATE TABLE stock_next (LIKE stock INCLUDING ALL);
INSERT INTO stock_next SELECT * FROM stock_staging;
ALTER TABLE stock RENAME TO stock_old;
ALTER INDEX stock_pkey RENAME TO stock_old_pkey;
ALTER TABLE stock_next RENAME TO stock;
ALTER INDEX stock_next_pkey RENAME TO stock_pkey;
DROP TABLE stock_old;
ANALYZE stock;
```

- Each statement is checked against the schema **of its moment**, as in a
  migration: `stock_next` exists from the first line on, `stock_old` after
  the rename.
- What PostgreSQL would refuse is reported: a table dropped while a view
  still reads it (a view follows a renamed table), a sequence still used by
  another table's default (`LIKE … INCLUDING ALL` copies `nextval` of the
  old table's sequence).
- At the end, the schema must be **the one it started from**, temporary
  objects aside: a forgotten index rename is an error
  (`script-changes-schema`), listing what differs. The script never becomes
  part of the project's schema; a lasting change belongs in a migration.
- No parameters: PostgreSQL binds none in DDL. A name that varies is a
  [choice](#variant-queries), repeated in each statement that names it.
- Not in a script: `VACUUM`, `CREATE INDEX CONCURRENTLY` (they cannot run
  in a transaction), `COPY` (its data stream), `BEGIN`/`COMMIT`/`SAVEPOINT`
  (the script is the transaction). Write them as their own queries.
- At run time, the statements go in a single simple-query message:
  PostgreSQL applies them all or none. Called on a transaction, they run in
  it.

## Fragments

A recurring piece of SQL (column list, expression, predicate) is written
once, in a `.sql` of `[macros] directory`, and inserted with `@name`:

```sql
-- macros/pages.sql
-- fragment: page_card(p)
-- A page's card, as lists display it.
p.id, p.title, p.status

-- fragment: published(p)
p.status = 'live' AND p.published_on <= current_date
```

```sql
-- name: recent_pages :many
SELECT @page_card(x) FROM pages x WHERE @published(x) ORDER BY x.id DESC;
-- analyzed and sent:
SELECT x.id, x.title, x.status FROM pages x
WHERE (x.status = 'live' AND x.published_on <= current_date) ORDER BY x.id DESC
```

- A fragment's parameters are **qualifiers**: `@page_card(x)` replaces
  `p.` with `x.`, `@page_card` removes it (`id, title, status`). Nothing
  else is substituted.
- A body that is a non-atomic expression is inserted in parentheses (the
  neighboring operator cannot split it); a list, an aliased item or an
  atom is inserted as-is.
- A fragment can contain parameters (`$status`): they become the query's,
  in order of first appearance **after** insertion.
- The fragment is checked where it is inserted; an error coming from its
  text is reported at the invocation (`@page_card(x)`).
- Fragments are also usable in the schema (`CREATE INDEX … ((@expr))`):
  the expression of an index and that of the queries that must use it can
  no longer diverge.

## Reference rows

`-> other` declares that the query returns rows of the same shape as those
of query `other` in the same file; `-> admin::pages::other` designates one
in another file, by its module from the root of the query directory. The
generated code reuses its row struct (`OtherRow`, or
`super::admin::pages::OtherRow`) instead of creating one.

```sql
-- name: page_card :optional
SELECT @page_card(p) FROM pages p WHERE p.id = $id;

-- name: pages_of_author :many -> page_card
SELECT @page_card(p) FROM pages p WHERE p.author = $author;
```

Checked, never forced: same columns in the same order, of the same type; a
column that is non-null in the reference must be non-null here too (a
nullable column in the reference accepts an always-present value). The
reference is a query in the same query directory, which does not itself
reuse the rows of another.

## Parameters

Two notations, **never mixed** within the same query:

| Notation | Example | Recommended |
|---|---|---|
| Named | `$page_id` | yes |
| Positional | `$1`, `$2` | for existing SQL |

Named parameters:

- same rule as query names: ASCII `snake_case` (`$page_id`, not
  `$pageId`);
- the same name used several times is **a single** parameter;
- the order of parameters is the order of **first appearance**;
- `$name` immediately followed by `$` is the start of a dollar-quoted
  string (`$tag$…$tag$`), not a parameter — a PostgreSQL rule;
- a `$name` inside a string or a comment is not a parameter.

Positional parameters: from `$1` to `$n` with no gap.

### Optional parameter: `$name?`

A `?` attached to the name declares that the value
may be missing: the parameter is nullable in the descriptor, `Option<T>` in
Rust, whatever the analysis infers. The query is written for it:

```sql
-- name: orders_of_restaurant :many
SELECT o.id, o.status FROM orders o
WHERE o.restaurant_id = $restaurant
  AND ($status?::order_status IS NULL OR o.status = $status);
```

- The marker on one occurrence is enough; it is removed from the SQL sent
  (`$2::order_status IS NULL OR o.status = $2`).
- A single prepared query: a missing filter is a true condition. When the
  plan must depend on which filters are present, see
  [variant queries](#variant-queries).
- The jsonb `?` operator is written surrounded by spaces
  (`$doc ? 'key'`); a positional parameter (`$1?`) is never optional.

### Rewriting

The SQL sent to the server is always positional. Each `$name` is replaced
by `$n`, `n` being its rank of first appearance:

```sql
UPDATE pages SET title = $title WHERE id = $id
-- sent:
UPDATE pages SET title = $1 WHERE id = $2
```

The rest of the text is preserved byte for byte (`$id::bigint` casts,
comments, formatting).

## Diagnostics

| Code | Case |
|---|---|
| `query-header-invalid` | invalid name, unknown cardinality, extra text, header not at start of line |
| `query-without-name` | SQL outside a named query (reported once per file) |
| `query-empty` | header without a statement |
| `query-multiple-statements` | more than one statement under a header |
| `query-duplicate-name` | name already used in the file (the first definition is kept) |
| `query-mixed-parameters` | `$name` and `$n` in the same query |
| `query-parameter-gap` | `$1`, `$3` without `$2` |
| `query-parameter-invalid` | `$0`, `$pageId` |
| `query-file-extension` | query file that is not a `.sql` |
| `parse-error` | file the SQL tokenizer cannot read (unterminated string…) |
| `macro-error` | unknown fragment in macro position, invalid arguments, recursive fragments |
| `query-row-mismatch` | `-> other`: reference not found or incompatible rows |

They add to the usual diagnostics (`column-not-found`, …) and follow
`[rules]` and the `-- pgzest-disable…` directives like all the others.

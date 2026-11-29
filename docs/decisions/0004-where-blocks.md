# 0004 — `WHERE` blocks beyond 256 variants

- **Status**: accepted (option D), 2026-11-29; done the same day
  (`crates/pgzest-query/src/guard.rs`, oracle
  `crates/pgzest-oracle/tests/guards.rs`)
- **Context**: siren adoption, gap 2 (`docs/adoption/siren.md`); PLAN.md P6
  (variant queries); principle "no SQL is composed at run time"

## Question

siren's search combines more than 15 optional filters (each list filter
with a `_not` twin, `_min`/`_max` dates), 3 text modes, 9 sorts, facets and
a capped count. Written with `[[ … ]]` blocks, that is 2^15 × 27 variants,
far beyond the 256 cap: every variant is described at compile time. siren
keeps a hand-written `tokio-postgres` path, unchecked where it matters
most.

siren's reason for blocks rather than one query with `$x?` predicates:
"the plan depends on which filters are present". How can pgzest check this
search, keep the plans, and stay within a compile-time budget?

## A measurement first

The runtime never runs a generic plan: a query goes through `query_typed`
(an unnamed statement, planned at bind time with its values) or, for a
project type, a statement prepared for that one call. PostgreSQL then
plans with the values as constants and folds what they decide. On
PostgreSQL 18, 200 000 rows, indexes on `naf` and `ville`:

```sql
SELECT count(*) FROM e
WHERE ($1::text IS NULL OR naf = $1) AND ($2::text IS NULL OR ville = $2);
```

| Values | Plan |
|---|---|
| `('42', NULL)` | Bitmap Index Scan on `e_naf_idx`, `naf = '42'` — the `ville` predicate is gone |
| `(NULL, NULL)` | Seq Scan, no filter at all |
| generic plan (`force_generic_plan`) | Parallel Seq Scan, `Filter: (($1 IS NULL) OR (naf = $1)) AND …` |

So with pgzest's runtime, an absent filter written as
`($x IS NULL OR …)` costs nothing and leaves no trace in the plan: the
plan per combination that blocks were meant to obtain is already obtained
by the server, per execution. Blocks are needed where the *shape* of the
query changes (a join, an ordering, a projection), not for a predicate
that is either there or not.

## Options

### A. Check `WHERE` blocks one by one, assemble the text at run time

The lead of the adoption note: a block that is a conjunct of a `WHERE`
cannot change the output columns or the other blocks' parameter types, so
each is checked once against the base query (*n* checks instead of 2^*n*);
the runtime concatenates the checked pieces, renumbering `$n`.

- ✅ Keeps the `[[ AND … ]]` syntax for any number of filters.
- ❌ Bends the principle: SQL is composed at run time, from checked
  pieces. Positional renumbering, piece order and spacing become runtime
  code to trust.
- ❌ 2^*n* distinct texts: as many entries in `pg_stat_statements`, no
  query identity to follow a search over time.
- ❌ Buys nothing the server does not already do (measurement above).

### B. A typed escape hatch (`pgzest_runtime::Dynamic`)

A base named query, fragments checked at compile time, appended at run
time; rows decoded by column name.

- ✅ Covers what nothing static can (DDL replayed from `pg_indexes`).
- ❌ Same composition as A, with less structure; checked pieces, unchecked
  assembly.

### C. Write `$x?` predicates today

`AND ($naf? IS NULL OR e.naf = ANY($naf))` per filter.

- ✅ Nothing to build: one query, one descriptor, plans per execution.
- ❌ Verbose and easy to get wrong (forgetting the `IS NULL` guard, the
  cast `$x?::text[]` needed to type the guard); siren rejected it, from the
  generic-plan intuition.

### D. A `WHERE` block is a guard (recommended)

A block that is a whole conjunct of a `WHERE` or `HAVING` clause (at any
level: in a `LATERAL` subquery too), whose parameter is used in it only, is
**not** a variant: it is rewritten into its guarded form, in the single SQL
text sent.

```sql
WHERE e.etat = 'A'
[[ AND e.naf = ANY($naf) ]]
[[ AND e.naf <> ALL($naf_not) ]]
[[ AND e.creation >= $creation_min ]]
-- sent (one text, always):
WHERE e.etat = 'A'
  AND ($1::text[] IS NULL OR e.naf = ANY($1))
  AND ($2::text[] IS NULL OR e.naf <> ALL($2))
  AND ($3::date IS NULL OR e.creation >= $3)
```

- The rewrite is exact: a block parameter is `Option<T>` and never NULL
  when provided (a `WHERE` block assigns nothing, so it never takes
  `Option<Option<T>>`); absent, the guard is `true`, provided, it is the
  predicate. The cast in the guard is the type the analysis established.
- Checked once: the guarded text is the analyzed text. Only the other
  blocks and the choices count towards the 256 (siren: 3 modes × 9 sorts
  = 27).
- No SQL composed at run time, one query identity, the Rust API unchanged
  (`Option<T>` fields).
- Plans: per execution, as measured. The condition is that the server
  plans with the values, which the runtime guarantees; a pooler that
  turns statements into server-side prepared ones with generic plans
  would lose it, as it would for any query. Stated in the guide.

Not covered by D, still variants: a block elsewhere (`JOIN … ON`, `ORDER
BY`, the projection), or one that is not a whole conjunct (`[[ OR … ]]`).

## Recommendation

D, measured above; A and B are not needed for siren's search. B stays the
answer for SQL that cannot exist at compile time (replaying
`pg_indexes.indexdef`), as a separate decision if a second project needs
it.

## If accepted

1. `dynamic::structure`: a block is a guard when it is a whole conjunct of
   a `WHERE`/`HAVING` (found on the AST of the reference variant) and its
   parameter appears nowhere else; guards are left out of the selections.
2. Rendering: `AND (<cast> IS NULL OR <predicate>)`, positions mapped back
   to the block for diagnostics.
3. Oracle: for each guard, `EXPLAIN` through the runtime's protocol
   (`query_typed`) with the value absent and present: the absent predicate
   leaves no filter; and the variant count of a siren-shaped search.
4. Guide: a block in `WHERE` costs nothing to the compile-time budget;
   variants are for the shape of a query.

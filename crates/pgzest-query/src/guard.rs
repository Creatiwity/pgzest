//! `WHERE` blocks sent as guards (decision 0004).
//!
//! A `[[ AND predicate ]]` block that is a whole conjunct of a `WHERE` or
//! `HAVING` clause, at any level, is not a variant: it is sent as
//! `AND ($n::type IS NULL OR (predicate))`. Absent, the guard is true;
//! provided, it is the predicate. The server plans with the values and
//! folds the absent guards away, so the plan is that of the variant, from a
//! single text checked once.

use std::ops::Range;

use pgzest_ast::Statement;
use pgzest_ast::expr::{BinaryOp, Expr, ExprKind};
use pgzest_ast::stmt::{
    CteQuery, InsertSource, JoinConstraint, SelectItem, SelectStmt, TableSource,
};

/// Ranges (in the parsed text) of every conjunct of every `WHERE` and
/// `HAVING` clause of `stmts`, subqueries included.
pub(crate) fn conjuncts(stmts: &[Statement]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for s in stmts {
        statement(s, &mut out);
    }
    out
}

fn statement(s: &Statement, out: &mut Vec<Range<usize>>) {
    match s {
        Statement::Select(q) => select(q, out),
        Statement::Insert(i) => {
            ctes(&i.with, out);
            if let InsertSource::Select(q) = &i.source {
                select(q, out);
            }
        }
        Statement::Update(u) => {
            ctes(&u.with, out);
            sources(u.from.iter().chain(u.joins.iter().map(|j| &j.table)), out);
            for a in &u.assignments {
                expr(&a.value, out);
            }
            clause(u.where_clause.as_ref(), out);
        }
        Statement::Delete(d) => {
            ctes(&d.with, out);
            sources(d.using.iter().chain(d.joins.iter().map(|j| &j.table)), out);
            clause(d.where_clause.as_ref(), out);
        }
        _ => {}
    }
}

fn ctes(with: &[pgzest_ast::stmt::Cte], out: &mut Vec<Range<usize>>) {
    for c in with {
        match &c.query {
            CteQuery::Select(q) => select(q, out),
            CteQuery::Modify(s) => statement(s, out),
        }
    }
}

fn sources<'a>(
    refs: impl Iterator<Item = &'a pgzest_ast::stmt::TableRef>,
    out: &mut Vec<Range<usize>>,
) {
    for t in refs {
        match &t.source {
            TableSource::Subquery { query, .. } => select(query, out),
            TableSource::Function { args, .. } => {
                for a in args {
                    expr(a, out);
                }
            }
            TableSource::Table(_) => {}
        }
    }
}

fn select(q: &SelectStmt, out: &mut Vec<Range<usize>>) {
    ctes(&q.with, out);
    sources(q.from.iter().chain(q.joins.iter().map(|j| &j.table)), out);
    for j in &q.joins {
        if let JoinConstraint::On(e) = &j.constraint {
            expr(e, out);
        }
    }
    for item in &q.columns {
        if let SelectItem::Expr { expr: e, .. } = item {
            expr(e, out);
        }
    }
    clause(q.where_clause.as_ref(), out);
    clause(q.having.as_ref(), out);
    for op in &q.set_ops {
        select(&op.select, out);
    }
}

/// A `WHERE` / `HAVING`: its conjuncts, then the subqueries inside.
fn clause(e: Option<&Expr>, out: &mut Vec<Range<usize>>) {
    let Some(e) = e else {
        return;
    };
    let mut leaves = Vec::new();
    flatten(e, &mut leaves);
    for leaf in leaves {
        out.push(leaf.span.start as usize..leaf.span.end as usize);
    }
    expr(e, out);
}

fn flatten<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match &e.kind {
        ExprKind::BinaryOp {
            left,
            op: BinaryOp::And,
            right,
        } => {
            flatten(left, out);
            flatten(right, out);
        }
        _ => out.push(e),
    }
}

/// Subqueries of an expression.
fn expr(e: &Expr, out: &mut Vec<Range<usize>>) {
    for q in e.subqueries() {
        select(q, out);
    }
    for c in e.children() {
        expr(c, out);
    }
}

/// The predicate of block text `inner` (`" AND p "`), as a range of it: what
/// follows the leading `AND`, trimmed. `None` if it does not start so.
pub(crate) fn predicate(inner: &str) -> Option<Range<usize>> {
    let start = inner.len() - inner.trim_start().len();
    let rest = &inner[start..];
    let and = rest.get(..3).filter(|k| k.eq_ignore_ascii_case("and"))?;
    let after = &rest[and.len()..];
    // `AND` followed by a separator, not `ANDROID`.
    if !after.starts_with(|c: char| c.is_whitespace() || c == '(') {
        return None;
    }
    let p_start = start + 3 + (after.len() - after.trim_start().len());
    let p_end = inner.trim_end().len();
    (p_start < p_end).then_some(p_start..p_end)
}

/// Is `pred` (a range of `text`) exactly one of `conjuncts`, give or take
/// parentheses? Only parentheses may surround the conjunct (an expression
/// span may also stop short of its own closing parenthesis, `x = ANY($a)`),
/// and the predicate must balance them: a block that is a conjunct of a
/// nested `AND` under an `OR` is no conjunct of the clause, and stays a
/// variant.
pub(crate) fn is_conjunct(text: &str, pred: &Range<usize>, conjuncts: &[Range<usize>]) -> bool {
    let p = &text[pred.clone()];
    if p.matches('(').count() != p.matches(')').count() {
        return false;
    }
    conjuncts.iter().any(|c| {
        c.start >= pred.start
            && c.end <= pred.end
            && c.start < c.end
            && text[pred.start..c.start]
                .chars()
                .all(|ch| ch == '(' || ch.is_whitespace())
            && text[c.end..pred.end]
                .chars()
                .all(|ch| ch == ')' || ch.is_whitespace())
    })
}

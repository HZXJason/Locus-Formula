//! Array methods use the same versioned storage as LIST statements.
//! Operands may mutate the receiver. Capture the final SSA versions only
//! after evaluating the last argument, without evaluating the receiver twice.
use super::{
    error, Binding, Compiler, Expr, FormulaError, IrOp, ListRef, MathUnaryOp, Reg, Scalar, Span,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Metric {
    Min,
    Max,
    Sum,
    Range,
    Avg,
    Median,
    Mode,
    Stdev,
    Variance,
    PercentRank,
    Nearest,
    Interpolate,
}

// With no field offset, publish the first occurrence of the object
// in this call, as a collection number plus a logical row position.
// The stride is independent of the current length and any ring wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RecordColumn {
    // The enclosing ordinal column and the field leading to this pool.
    // A single edge per column keeps the IR fixed-size at any nesting depth.
    pub parent: Option<(Reg, u16)>,
    pub records: ListRef,
    pub offset: Option<u16>,
    pub scope: u16,
    pub part: u16,
}

impl RecordColumn {
    pub(crate) fn start(part: usize) -> usize {
        part * super::MAX_LIST_CAPACITY
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Query {
    // A target-only output. Its SSA dependency keeps the final list
    // version live until the target packet is assembled.
    Snapshot {
        capacity: usize,
        text: bool,
        column: Option<RecordColumn>,
    },
    Get(Reg),
    Path {
        records: ListRef,
        x: Option<u16>,
        time: Option<u16>,
        price: u16,
        dual: bool,
        when: Option<Reg>,
    },
    Join {
        separator: Reg,
        numeric: bool,
    },
    Binary(super::order::Key, Reg, super::order::Search),
    Every,
    Some,
    Find {
        value: Reg,
        last: bool,
        includes: bool,
    },
    Measure(Metric, Option<Reg>),
    Covariance(ListRef, Option<Reg>),
}

impl Query {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        match self {
            Self::Snapshot {
                column: Some(c), ..
            } => {
                visit(&mut c.records.root);
                visit(&mut c.records.version);
                if let Some((reg, _)) = &mut c.parent {
                    visit(reg);
                }
            }
            Self::Path { records, when, .. } => {
                visit(&mut records.root);
                visit(&mut records.version);
                if let Some(gate) = when {
                    visit(gate);
                }
            }
            Self::Join { separator: x, .. }
            | Self::Get(x)
            | Self::Find { value: x, .. }
            | Self::Measure(_, Some(x)) => visit(x),
            Self::Binary(key, value, _) => {
                visit(value);
                key.inputs(visit);
            }
            Self::Covariance(rhs, biased) => {
                visit(&mut rhs.root);
                visit(&mut rhs.version);
                if let Some(x) = biased {
                    visit(x);
                }
            }
            _ => {}
        }
    }
}

pub(in crate::formula::parser) fn accepts(op: &str, n: usize) -> bool {
    match op {
        "FIRST" | "LAST" | "SIZE" | "EVERY" | "SOME" | "AVG" | "SUM" | "RANGE" | "MEDIAN"
        | "MODE" => n == 0,
        "GET"
        | "JOIN"
        | "INDEXOF"
        | "LASTINDEXOF"
        | "INCLUDES"
        | "PERCENTRANK"
        | "PERCENTILE_NEAREST_RANK"
        | "PERCENTILE_LINEAR_INTERPOLATION" => n == 1,
        "MIN" | "MAX" | "STDEV" | "VARIANCE" => n <= 1,
        "COVARIANCE" | "BINARY_SEARCH" | "BINARY_SEARCH_LEFTMOST" | "BINARY_SEARCH_RIGHTMOST" => {
            (1..=2).contains(&n)
        }
        _ => false,
    }
}

pub(super) fn argument<'a>(arg: &'a Expr, expected: &str) -> Result<&'a Expr, FormulaError> {
    if let Expr::Named { name, value, span } = arg {
        if super::super::mode::builtin_label(name) != expected {
            return Err(error(*span, format!("Expected argument '{expected}'")));
        }
        return Ok(value);
    }
    Ok(arg)
}

impl Compiler<'_> {
    pub(super) fn list_number(&self, root: Reg, span: Span) -> Result<Scalar, FormulaError> {
        if self.list_pool(root).is_none() {
            if let kind @ (Scalar::Int | Scalar::Float) =
                self.list_kind(root).unwrap_or(Scalar::Float)
            {
                return Ok(kind);
            }
        }
        Err(error(
            span,
            "This LIST method requires INT or FLOAT elements",
        ))
    }

    pub(super) fn list_argument(
        &mut self,
        arg: &Expr,
        name: &str,
        kind: Scalar,
    ) -> Result<Reg, FormulaError> {
        let value = self.scalar_expr(argument(arg, name)?)?;
        self.checked_scalar(name, Some(kind), value, arg.span())
    }

    pub(super) fn list_value(
        &mut self,
        root: Reg,
        r: Reg,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        if let Some(pool) = self.list_pool(root) {
            return Ok(Binding::Record { pool, id: r });
        }
        Ok(Binding::Series(match self.list_kind(root) {
            Some(Scalar::Bool) => self.emit_math_unary(MathUnaryOp::Bool, r, span)?,
            Some(kind) => self.tag(r, kind),
            None => r,
        }))
    }

    pub(in crate::formula::parser) fn list_query(
        &mut self,
        root: Reg,
        op: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<Binding, FormulaError> {
        use Metric::*;
        if !accepts(op, args.len()) {
            return Err(error(
                span,
                format!("Invalid LIST method or argument count for .{op}"),
            ));
        }
        let mut output = Scalar::Int;
        let query = match op {
            "JOIN" => {
                let numeric = self.list_kind(root) != Some(Scalar::Text);
                if numeric {
                    self.list_number(root, span)?;
                }
                let separator = self.list_argument(&args[0], "SEPARATOR", Scalar::Text)?;
                output = Scalar::Text;
                Query::Join { separator, numeric }
            }
            "SIZE" => return self.read_list(root, None, span).map(Binding::Series),
            "FIRST" | "LAST" | "GET" => Query::Get(match op {
                "FIRST" => self.emit_const(0., span)?,
                "LAST" => self.emit_const(-1., span)?,
                _ => self.list_argument(&args[0], "INDEX", Scalar::Int)?,
            }),
            "EVERY" | "SOME" => {
                if self.list_kind(root) != Some(Scalar::Bool) {
                    self.list_number(root, span)?;
                }
                output = Scalar::Bool;
                if op == "EVERY" {
                    Query::Every
                } else {
                    Query::Some
                }
            }
            "INDEXOF" | "LASTINDEXOF" | "INCLUDES" => {
                let includes = op == "INCLUDES";
                if includes {
                    output = Scalar::Bool;
                }
                let value = self.list_item(root, argument(&args[0], "VALUE")?)?;
                Query::Find {
                    value,
                    last: op == "LASTINDEXOF",
                    includes,
                }
            }
            "BINARY_SEARCH" | "BINARY_SEARCH_LEFTMOST" | "BINARY_SEARCH_RIGHTMOST" => {
                self.list_search(root, op, args, span)?
            }
            "COVARIANCE" => {
                self.list_number(root, span)?;
                let Binding::List(other) = self.binding(argument(&args[0], "ID2")?)? else {
                    return Err(error(
                        args[0].span(),
                        "COVARIANCE expects another numeric LIST",
                    ));
                };
                self.list_number(other, args[0].span())?;
                let biased = args
                    .get(1)
                    .map(|arg| self.list_argument(arg, "BIASED", Scalar::Bool))
                    .transpose()?;
                output = Scalar::Float;
                Query::Covariance(self.list_ref(other), biased)
            }
            _ => {
                output = self.list_number(root, span)?;
                let metric = match op {
                    "MIN" => Min,
                    "MAX" => Max,
                    "SUM" => Sum,
                    "RANGE" => Range,
                    "AVG" => Avg,
                    "MODE" => Mode,
                    "MEDIAN" => Median,
                    "VARIANCE" => Variance,
                    "STDEV" => Stdev,
                    "PERCENTRANK" => PercentRank,
                    "PERCENTILE_NEAREST_RANK" => Nearest,
                    "PERCENTILE_LINEAR_INTERPOLATION" => Interpolate,
                    _ => unreachable!("validated method"),
                };
                let arg = args
                    .first()
                    .map(|a| match metric {
                        Min | Max => self.list_argument(a, "NTH", Scalar::Int),
                        Variance | Stdev => self.list_argument(a, "BIASED", Scalar::Bool),
                        PercentRank => self.list_argument(a, "INDEX", Scalar::Int),
                        Nearest | Interpolate => self.list_argument(a, "PERCENTAGE", Scalar::Float),
                        _ => unreachable!("no argument"),
                    })
                    .transpose()?;
                Query::Measure(metric, arg)
            }
        };
        if let Query::Get(index) = query {
            self.check_list_index(root, index, op == "LAST", span)?;
        }
        let r = self.emit(
            IrOp::ListQuery {
                list: self.list_ref(root),
                query,
            },
            span,
        )?;
        if matches!(query, Query::Get(_)) {
            return self.list_value(root, r, span);
        }
        let result = match output {
            Scalar::Int if matches!(query, Query::Measure(..)) => {
                self.emit_math_unary(MathUnaryOp::Int, r, span)?
            }
            Scalar::Bool => self.emit_math_unary(MathUnaryOp::Bool, r, span)?,
            other => self.tag(r, other),
        };
        Ok(Binding::Series(result))
    }
}

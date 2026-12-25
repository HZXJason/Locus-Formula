//! Bind once per compiler pass. Function capture and result inference must
//! see the same expression as lowering, even when it comes first or last.
use super::{error, Expr, FormulaError, Span};

pub(in crate::formula::parser) struct Arguments<'a> {
    pub(super) symbol: &'a Expr,
    pub(super) timeframe: &'a Expr,
    pub(in crate::formula::parser) expression: &'a Expr,
    pub(super) option: Option<&'a Expr>,
    pub(super) count: Option<&'a Expr>,
    pub(super) ignore_symbol: Option<&'a Expr>,
    pub(super) gaps: Option<&'a Expr>,
    pub(super) lookahead: Option<&'a Expr>,
    pub(super) currency: Option<&'a Expr>,
}

impl<'a> Arguments<'a> {
    pub(in crate::formula::parser) fn capture(
        &self,
        width: usize,
    ) -> impl DoubleEndedIterator<Item = (&'a Expr, usize)> {
        [
            (Some(self.symbol), 1),
            (Some(self.timeframe), 1),
            (Some(self.expression), width),
            (self.option, 1),
            (self.count, 1),
            (self.ignore_symbol, 1),
            (self.gaps, 1),
            (self.lookahead, 1),
            (self.currency, 1),
        ]
        .into_iter()
        .filter_map(|(arg, n)| Some((arg?, n)))
    }
}

pub(in crate::formula::parser) fn arguments<'a>(
    key: &str,
    args: &'a [Expr],
    span: Span,
) -> Result<Arguments<'a>, FormulaError> {
    // v5 and v6 share these positional layouts. The two saved Locus
    // signatures use the same slots but have a different fourth argument.
    let lower = matches!(key, "REQUEST_LOWER" | "REQUEST.SECURITY_LOWER_TF");
    let positional: &[usize] = match key {
        "REQUEST.SECURITY" => &[0, 1, 2, 6, 7, 5, 8, 4],
        "REQUEST.SECURITY_LOWER_TF" => &[0, 1, 2, 5, 8, 3, 4],
        _ => &[0, 1, 2, 3, 4, 5],
    };
    let names = [
        "SYMBOL",
        "TIMEFRAME",
        "EXPRESSION",
        if lower {
            "IGNORE_INVALID_TIMEFRAME"
        } else {
            "MODE"
        },
        "CALC_BARS_COUNT",
        "IGNORE_INVALID_SYMBOL",
        "GAPS",
        "LOOKAHEAD",
        "CURRENCY",
    ];
    let mut slots = [None; 9];
    let mut named = false;
    for (index, arg) in args.iter().enumerate() {
        let (slot, value) = if let Expr::Named { name, value, span } = arg {
            named = true;
            let i = names
                .iter()
                .position(|s| name == s)
                .filter(|i| !lower || !matches!(*i, 6 | 7))
                .filter(|i| key != "REQUEST.SECURITY" || *i != 3)
                .ok_or_else(|| error(*span, &format!("Unknown {key} argument {name}")))?;
            (i, value.as_ref())
        } else {
            if index >= positional.len() && !named {
                return Err(error(
                    arg.span(),
                    &format!(
                        "{key} accepts at most {} positional arguments",
                        positional.len()
                    ),
                ));
            }
            if named {
                return Err(error(
                    arg.span(),
                    "Expected positional arguments before named arguments",
                ));
            }
            (positional[index], arg)
        };
        if slots[slot].replace(value).is_some() {
            return Err(error(
                arg.span(),
                &format!("Duplicate {key} argument {}", names[slot]),
            ));
        }
    }
    if let Some(mode) = slots[3] {
        if slots[6].is_some() || slots[7].is_some() {
            return Err(error(
                mode.span(),
                "REQUEST mode cannot be combined with gaps or lookahead",
            ));
        }
    }
    let required = |i: usize| {
        slots[i].ok_or_else(|| error(span, &format!("Missing {key} argument {}", names[i])))
    };
    Ok(Arguments {
        symbol: required(0)?,
        timeframe: required(1)?,
        expression: required(2)?,
        option: slots[3],
        count: slots[4],
        ignore_symbol: slots[5],
        gaps: slots[6],
        lookahead: slots[7],
        currency: slots[8],
    })
}

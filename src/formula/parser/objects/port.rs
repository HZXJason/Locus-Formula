//! Dotted names share automatic IDs, query state, packed events and FIFO
//! lifetimes with explicit collections. No new runtime registry.
use super::super::{tokenize, LanguageMode, Parser, Token, TokenKind};
use super::{error, eval_const_number, Binding, Compiler, Expr, FormulaError, Scalar, Span};
use std::collections::HashSet;

const FAMILIES: [(&str, &str); 6] = [
    ("LINE", "LINES"),
    ("BOX", "BOXES"),
    ("LABEL", "LABELS"),
    ("POLYLINE", "POLYLINES"),
    ("LINEFILL", "LINEFILLS"),
    ("TABLE", "TABLES"),
];
pub(in super::super) const POINT: &str = "$CHART_POINT";
fn family(key: &str) -> Option<usize> {
    FAMILIES
        .iter()
        .position(|(ns, _)| key.eq_ignore_ascii_case(ns))
}
fn private(ns: &str) -> String {
    ["$", ns].concat()
}
#[derive(Default)]
pub(in super::super) struct Implicit {
    bound: HashSet<String>,
    pub(in super::super) parameters: Vec<String>,
    sites: [Option<Span>; 6],
    point: bool,
    grid: [usize; 2],
    pub(in super::super) limits: [Option<usize>; 6],
}
fn preset(ns: &str, member: &str) -> Option<String> {
    let name = match ns {
        "LINE" | "LABEL" => member.strip_prefix("STYLE_")?,
        "TEXT" => member
            .strip_prefix("ALIGN_")
            .or_else(|| member.strip_prefix("WRAP_"))
            .or_else(|| member.strip_prefix("FORMAT_"))?,
        "FONT" => member.strip_prefix("FAMILY_")?,
        "XLOC" if member == "BAR_TIME" => "TIMESTAMP",
        "XLOC" | "YLOC" | "SIZE" | "POSITION" | "EXTEND" => member,
        _ => return None,
    };
    let valid = match ns {
        "LINE" => super::Style::Line.code(name).is_some(),
        "LABEL" => super::Style::Label.code(name).is_some(),
        "TEXT" => matches!(
            name,
            "LEFT" | "RIGHT" | "CENTER" | "TOP" | "BOTTOM" | "NONE" | "AUTO" | "BOLD" | "ITALIC"
        ),
        "FONT" => super::Style::Family.code(name).is_some(),
        "XLOC" => super::Style::Horizontal.code(name).is_some(),
        "YLOC" => super::Style::Location.code(name).is_some(),
        "SIZE" => super::Style::LabelSize.code(name).is_some(),
        "POSITION" => matches!(
            name.split_once('_'),
            Some(("TOP" | "MIDDLE" | "BOTTOM", "LEFT" | "CENTER" | "RIGHT"))
        ),
        _ => matches!(name, "LEFT" | "RIGHT" | "NONE" | "BOTH"),
    };
    // Extension's dynamic operand uses the existing uppercase dictionary.
    valid.then(|| {
        if ns == "EXTEND" {
            name.to_owned()
        } else {
            name.to_ascii_lowercase()
        }
    })
}

// LIST and MATRIX take their element type first, MAP takes it after the key
// type. Distinguish these slots from ordinary arguments such as f(line, 2).
fn is_collection_element_type(before: &[Token], after: &[Token], mode: LanguageMode) -> bool {
    use TokenKind as K;
    let significant = |t: &&Token| t.kind != K::Newline;
    let next = after.iter().find(significant).map(|t| &t.kind);
    // A declared LIST<line> parameter needs a pool even when its overload
    // is declared in a library without a call to line.new in that script.
    if next == Some(&K::Gt) && mode != LanguageMode::Legacy {
        let mut prefix = before.iter().rev().filter(significant).map(|t| &t.kind);
        return prefix.next() == Some(&K::Lt)
            && matches!(prefix.next(), Some(K::Ident(name)) if name.eq_ignore_ascii_case("LIST"))
            && prefix.next() != Some(&K::Dot);
    }
    if !matches!(next, Some(K::Comma | K::RParen)) {
        return false;
    }
    let mut prefix = before.iter().rev().filter(significant).map(|t| &t.kind);
    let map = match prefix.next() {
        Some(K::Comma)
            if matches!(prefix.next(), Some(K::Ident(_))) && prefix.next() == Some(&K::LParen) =>
        {
            true
        }
        Some(K::LParen) => false,
        _ => return false,
    };
    let Some(K::Ident(name)) = prefix.next() else {
        return false;
    };
    if prefix.next() == Some(&K::Dot) {
        return false;
    }
    if map {
        name.eq_ignore_ascii_case("MAP")
    } else {
        // Legacy LIST(line) can use a function parameter as its sole capacity.
        name.eq_ignore_ascii_case("MATRIX")
            || (name.eq_ignore_ascii_case("LIST")
                && (mode != LanguageMode::Legacy || next == Some(&K::Comma)))
    }
}

// Only rewrite complete token sequences, preserving source locations.
pub(in super::super) fn prepare(
    mut tokens: Vec<Token>,
    mode: LanguageMode,
) -> (Vec<Token>, Implicit) {
    let mut plan = Implicit::default();
    let mut declared = [false; FAMILIES.len()];
    for (i, pair) in tokens.windows(2).enumerate() {
        if i > 0
            && matches!(
                tokens[i - 1].kind,
                TokenKind::Comma | TokenKind::LParen | TokenKind::Dot
            )
        {
            continue;
        }
        if let (TokenKind::Ident(kind), TokenKind::Ident(name)) = (&pair[0].kind, &pair[1].kind) {
            if kind.eq_ignore_ascii_case("TYPE") || kind.eq_ignore_ascii_case("ENUM") {
                if let Some(id) = family(name) {
                    declared[id] = true;
                }
            }
        }
        if let [Token {
            kind: TokenKind::Ident(id),
            ..
        }, Token {
            kind: TokenKind::ColonEq | TokenKind::Colon,
            ..
        }] = pair
        {
            if pair[1].kind == TokenKind::ColonEq
                || i == 0
                || matches!(
                    tokens[i - 1].kind,
                    TokenKind::Semicolon | TokenKind::Newline
                )
            {
                plan.bound.insert(id.to_ascii_uppercase());
            }
        }
    }
    let mut read = 0;
    let mut write = 0;
    while read < tokens.len() {
        let mut len = 1;
        // Allocate handle types before parsing so their pool indices cannot
        // change when a constructor appears later (or never appears).
        if let TokenKind::Ident(ns) = &tokens[read].kind {
            if let Some(i) = family(ns) {
                let annotation = matches!(
                    tokens.get(read + 1).map(|t| &t.kind),
                    Some(TokenKind::Ident(_))
                ) && matches!(
                    tokens.get(read + 2).map(|t| &t.kind),
                    Some(TokenKind::ColonEq | TokenKind::Comma | TokenKind::Eq | TokenKind::RParen)
                );
                let element_type = !declared[i]
                    && is_collection_element_type(&tokens[..write], &tokens[read + 1..], mode);
                if (annotation || element_type) && !plan.bound.contains(FAMILIES[i].0) {
                    plan.register(i, tokens[read].span);
                }
            }
        }
        if (write == 0 || tokens[write - 1].kind != TokenKind::Dot)
            && tokens
                .get(read + 1)
                .is_some_and(|t| t.kind == TokenKind::Dot)
        {
            if let (
                TokenKind::Ident(raw),
                Some(Token {
                    kind: TokenKind::Ident(field),
                    ..
                }),
            ) = (&tokens[read].kind, tokens.get(read + 2))
            {
                let ns = raw.to_ascii_uppercase();
                let member = field.to_ascii_uppercase();
                if !plan.bound.contains(&ns) {
                    if ns == "CHART" && member == "POINT" {
                        plan.point = true;
                        tokens[read].kind = TokenKind::Ident(POINT.into());
                        len = 3;
                    } else if let Some(i) = family(&ns) {
                        if matches!(member.as_str(), "NEW" | "ALL") {
                            plan.register(i, tokens[read].span);
                        }
                    }
                }
            }
        }
        if read != write {
            tokens.swap(read, write);
        }
        write += 1;
        read += len;
    }
    tokens.truncate(write);
    (tokens, plan)
}
impl Implicit {
    fn register(&mut self, i: usize, at: Span) {
        self.sites[i].get_or_insert(at);
        if FAMILIES[i].0 == "LINEFILL" {
            self.sites[0].get_or_insert(at);
        }
    }
    pub(in super::super) fn preset(&self, base: &Expr, member: &str) -> Option<String> {
        let Expr::Ident(name, _) = base else {
            return None;
        };
        let ns = name.to_ascii_uppercase();
        if self.bound.contains(&ns) || self.parameters.contains(&ns) {
            return None;
        }
        preset(&ns, member)
    }
    pub(in super::super) fn scalar(&self, key: &str) -> Option<Scalar> {
        let i = family(key)?;
        self.sites[i]?;
        Some(Scalar::handle(self.sites[..i].iter().flatten().count()))
    }
    pub(in super::super) fn observe(
        &mut self,
        base: &Expr,
        member: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<(), FormulaError> {
        if member != "NEW"
            || self.sites[5].is_none()
            || !matches!(base,Expr::Ident(ns,_) if ns.eq_ignore_ascii_case("TABLE"))
        {
            return Ok(());
        }
        for (i, arg) in args.iter().enumerate() {
            let (n, expr) = match arg {
                Expr::Named { name, value, .. } if name == "COLUMNS" => (0, &**value),
                Expr::Named { name, value, .. } if name == "ROWS" => (1, &**value),
                Expr::Named { .. } => continue,
                _ if i == 1 || i == 2 => (i - 1, arg),
                _ => continue,
            };
            let v=eval_const_number(expr).ok().filter(|v|v.fract()==0. && (1.0..=100_000.0).contains(v))
                .ok_or_else(||error(at,"table.new needs constant positive dimensions. Use TABLES with a declared maximum for dynamic sizing"))?;
            self.grid[n] = self.grid[n].max(v as usize);
        }
        Ok(())
    }
    pub(in super::super) fn install(&self, c: &mut Compiler<'_>) -> Result<(), FormulaError> {
        if self.point {
            let mut tokens = tokenize("TYPE ChartPoint(INT Time, INT Index, FLOAT Price)")?;
            tokens[1].kind = TokenKind::Ident(POINT.into());
            c.declare_record(Parser::new(tokens).parse_record()?)?;
        }
        for (i, site) in self.sites.iter().enumerate() {
            let Some(at) = *site else { continue };
            let (ns, kind) = FAMILIES[i];
            let val = |n: usize| Expr::Number(n as f64, at, false);
            let id = |s: &str| Expr::Ident(s.into(), at);
            let blue = Expr::Color("#2196f3".into(), at);
            let capacity = if ns == "TABLE" {
                let cells = self.grid[0].max(1).saturating_mul(self.grid[1].max(1));
                (super::MAX_TABLE_CELLS / cells).clamp(1, super::MAX_TABLES)
            } else {
                self.limits[i].unwrap_or(50)
            };
            let mut args = vec![val(capacity)];
            match ns {
                "TABLE" => args.extend([
                    id("TOP_RIGHT"),
                    val(self.grid[0].max(1)),
                    val(self.grid[1].max(1)),
                ]),
                "LINEFILL" => args.extend([id("$LINE"), blue]),
                "LABEL" => args.extend([
                    Expr::Str(String::new(), at),
                    Expr::Color("#000000".into(), at),
                    named("STYLE", id("LABEL_DOWN")),
                ]),
                "BOX" => args.extend([blue.clone(), blue]),
                _ => args.push(blue),
            }
            if i < 3 {
                args.extend([named("IDS", id("AUTO")), named("XLOC", id("BAR_INDEX"))]);
            }
            c.declare_objects(private(ns), kind, &args, at)?;
        }
        Ok(())
    }
}
fn named(name: &str, value: Expr) -> Expr {
    Expr::Named {
        name: name.to_owned(),
        span: value.span(),
        value: Box::new(value),
    }
}
pub(in super::super) fn namespace(args: &[Expr]) -> Option<String> {
    let Expr::Ident(raw, _) = args.first()? else {
        return None;
    };
    (raw == POINT || family(raw).is_some()).then(|| raw.to_ascii_uppercase())
}
pub(in super::super) fn is_handle_method(op: &str) -> bool {
    matches!(op, "DELETE" | "CELL" | "MERGE_CELLS" | "CLEAR")
        || op.starts_with("SET_")
        || op.starts_with("GET_")
        || op.starts_with("CELL_SET_")
}

fn property<'a>(ns: &str, name: &'a str) -> &'a str {
    match (ns, name) {
        ("LABEL", "COLOR") => "FILL",
        ("LABEL", "TEXTCOLOR") => "COLOR",
        ("BOX", "BGCOLOR") | ("POLYLINE", "FILL_COLOR") => "FILL",
        ("BOX", "BORDER_COLOR") | ("POLYLINE", "LINE_COLOR") => "COLOR",
        ("BOX", "BORDER_STYLE") | ("POLYLINE", "LINE_STYLE") => "STYLE",
        ("BOX", "BORDER_WIDTH") | ("POLYLINE", "LINE_WIDTH") => "WIDTH",
        ("BOX" | "LINE", "FIRST_POINT") => "FIRST",
        ("BOX" | "LINE", "SECOND_POINT") => "SECOND",
        _ => name,
    }
}
fn options(ns: &str) -> &'static [&'static str] {
    match ns {
        "LINE" => &["XLOC", "EXTEND", "COLOR", "STYLE", "WIDTH", "FORCE_OVERLAY"],
        "BOX" => &[
            "BORDER_COLOR",
            "BORDER_WIDTH",
            "BORDER_STYLE",
            "EXTEND",
            "XLOC",
            "BGCOLOR",
            "TEXT",
            "TEXT_SIZE",
            "TEXT_COLOR",
            "TEXT_HALIGN",
            "TEXT_VALIGN",
            "TEXT_WRAP",
            "TEXT_FONT_FAMILY",
            "FORCE_OVERLAY",
            "TEXT_FORMATTING",
        ],
        "LABEL" => &[
            "TEXT",
            "XLOC",
            "YLOC",
            "COLOR",
            "STYLE",
            "TEXTCOLOR",
            "SIZE",
            "TEXTALIGN",
            "TOOLTIP",
            "TEXT_FONT_FAMILY",
            "FORCE_OVERLAY",
            "TEXT_FORMATTING",
        ],
        "TABLE" => &[
            "POSITION",
            "COLUMNS",
            "ROWS",
            "BGCOLOR",
            "FRAME_COLOR",
            "FRAME_WIDTH",
            "BORDER_COLOR",
            "BORDER_WIDTH",
            "FORCE_OVERLAY",
        ],
        "POLYLINE" => &[
            "CURVED",
            "CLOSED",
            "XLOC",
            "LINE_COLOR",
            "FILL_COLOR",
            "LINE_STYLE",
            "LINE_WIDTH",
            "FORCE_OVERLAY",
        ],
        _ => &[],
    }
}
fn append_options(
    dst: &mut Vec<Expr>,
    ns: &str,
    names: &[&str],
    args: &[Expr],
) -> Result<(), FormulaError> {
    let mut named_seen = false;
    let mut seen = HashSet::new();
    for (i, arg) in args.iter().enumerate() {
        let (name, value) = match arg {
            Expr::Named { name, value, .. } => {
                named_seen = true;
                let label = super::super::mode::builtin_label(name);
                let option = names
                    .iter()
                    .copied()
                    .find(|&key| key == label)
                    .ok_or_else(|| error(arg.span(), format!("Unknown {ns} option '{name}'")))?;
                (option, &**value)
            }
            _ if named_seen => {
                return Err(error(
                    arg.span(),
                    "Place positional arguments before named options",
                ))
            }
            _ => (
                *names
                    .get(i)
                    .ok_or_else(|| error(arg.span(), "Too many drawing arguments"))?,
                arg,
            ),
        };
        if !seen.insert(name) {
            return Err(error(arg.span(), format!("Duplicate {ns} option '{name}'")));
        }
        dst.push(named(property(ns, name), value.clone()));
    }
    if ns == "TABLE"
        && names.first() == Some(&"POSITION")
        && !names[..3].iter().all(|key| seen.contains(key))
    {
        return Err(error(
            dst[0].span(),
            "table.new expects position, columns and rows",
        ));
    }
    Ok(())
}

impl Compiler<'_> {
    pub(in super::super) fn drawing_member(&self, key: &str) -> Option<Scalar> {
        family(key).and_then(|_| self.objects.handle_type(&private(key)))
    }

    pub(in super::super) fn drawing_array(
        &mut self,
        ns: &str,
        span: Span,
    ) -> Result<Binding, FormulaError> {
        self.all_drawings(&Expr::Ident(private(ns), span), span)
    }

    fn make_point(
        &mut self,
        member: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<Binding, FormulaError> {
        let id = |s: &str| Expr::Ident(s.into(), at);
        let values=match (member,args) {
            (".NEW",[_,_,_])=>args.to_vec(),
            (".NOW",[]|[_])=>vec![id("BAR_TIME"),id("BAR_INDEX"),args.first().cloned().unwrap_or_else(||id("C"))],
            (".FROM_TIME",[x,y])=>vec![x.clone(),id("NA"),y.clone()],
            (".FROM_INDEX",[x,y])=>vec![id("NA"),x.clone(),y.clone()],
            (".COPY",[p])=> {
                let value=self.copy_value(p,at)?;
                if !matches!(value,Binding::Record{pool,..} if self.records.pool(POINT)==Some(pool)){
                    return Err(error(at,"chart.point.copy expects a chart point"));
                }
                return Ok(value);
            }
            _=>return Err(error(at,"Expected chart.point.new(time,index,price), now([price]), from_index, from_time or copy")),
        };
        self.binding(&Expr::Call {
            name: POINT.into(),
            args: values,
            span: at,
        })
    }

    // The receiver and mandatory arguments may call helpers with side
    // effects. Freeze them once, in source order, before reordering slots.
    fn with_port_args<T>(
        &mut self,
        f: impl FnOnce(&mut Self, &mut Vec<(String, Option<Binding>)>) -> Result<T, FormulaError>,
    ) -> Result<T, FormulaError> {
        let mut saved = vec![];
        let result = f(self, &mut saved);
        for (id, old) in saved.into_iter().rev() {
            self.objects.names.remove(&id);
            self.objects.symbols.remove(&id);
            if let Some(v) = old {
                self.env.insert(id, v);
            } else {
                self.env.remove(&id);
            }
        }
        result
    }

    fn port_arg(
        &mut self,
        value: Binding,
        saved: &mut Vec<(String, Option<Binding>)>,
        at: Span,
    ) -> Expr {
        let name = format!("$DRAW_{}_{}", self.expr_depth, saved.len());
        saved.push((name.clone(), self.env.insert(name.clone(), value)));
        Expr::Ident(name, at)
    }

    fn construct_drawing(
        &mut self,
        ns: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<Binding, FormulaError> {
        self.with_port_args(|c, saved| {
            let mut out = vec![Expr::Ident(private(ns), at)];
            let mut params: &[&str] = match ns {
                "BOX" => &["LEFT", "TOP", "RIGHT", "BOTTOM"],
                "LINE" => &["X1", "Y1", "X2", "Y2"],
                "LABEL" => &["X", "Y"],
                "LINEFILL" => &["LINE1", "LINE2", "COLOR"],
                "POLYLINE" => &["POINTS"],
                "TABLE" => &[],
                _ => return Err(error(at, "Unknown drawing constructor")),
            };
            let mut slots = [None, None, None, None];
            let mut points = false;
            let mut named_seen = false;
            for (i, arg) in args.iter().enumerate() {
                if i >= params.len() {
                    break;
                }
                let (key, expr) = match arg {
                    Expr::Named { name, value, .. } => {
                        named_seen = true;
                        (Some(name.as_str()), &**value)
                    }
                    _ if named_seen => {
                        return Err(error(arg.span(), "Place positional coordinates first"))
                    }
                    _ => (None, arg),
                };
                let v = c.binding(expr)?;
                if i == 0
                    && matches!(v, Binding::Record { .. })
                    && matches!(ns, "BOX" | "LINE" | "LABEL")
                {
                    points = true;
                    params = match ns {
                        "BOX" => &["TOP_LEFT", "BOTTOM_RIGHT"],
                        "LABEL" => &["POINT"],
                        _ => &["FIRST_POINT", "SECOND_POINT"],
                    };
                }
                let slot = match key {
                    Some(key) => params.iter().position(|x| *x == key).ok_or_else(|| {
                        error(
                            arg.span(),
                            format!("Expected {ns} coordinates before options"),
                        )
                    })?,
                    None => i,
                };
                if slots[slot].is_some() {
                    return Err(error(arg.span(), "Duplicate drawing coordinate"));
                }
                // Literal columns remain compact. Temporary names must
                // never alias another constructor at this expression depth.
                slots[slot] = Some(if matches!(expr, Expr::Number(..) | Expr::Color(..)) {
                    expr.clone()
                } else {
                    c.port_arg(v, saved, expr.span())
                });
            }
            for slot in slots.into_iter().take(params.len()) {
                out.push(slot.ok_or_else(|| {
                    error(at, format!("Missing coordinate or argument for {ns}.new"))
                })?);
            }
            let remaining = &args[params.len()..];
            if named_seen && remaining.iter().any(|e| !matches!(e, Expr::Named { .. })) {
                return Err(error(at, "Place positional arguments first"));
            }
            append_options(&mut out, ns, options(ns), remaining)?;
            if ns == "LABEL"
                && !out
                    .iter()
                    .any(|v| matches!(v,Expr::Named{name,..} if name=="FILL"))
            {
                out.push(named("FILL", Expr::Color("#2196f3".into(), at)));
            }
            let command = match ns {
                "TABLE" => "NEWTABLE",
                "POLYLINE" => "NEWPOLYLINE",
                "LINEFILL" => "NEWFILL",
                _ if points => "NEWOBJ",
                "LINE" => "NEWLINE",
                "BOX" => "NEWBOX",
                _ => "NEWLABEL",
            };
            c.new_drawing(command, &out, at).map(Binding::Series)
        })
    }

    pub(in super::super) fn namespace_call(
        &mut self,
        ns: &str,
        member: &str,
        args: &[Expr],
        at: Span,
    ) -> Result<Binding, FormulaError> {
        if ns == POINT {
            return self.make_point(member, args, at);
        }
        if member == ".NEW" {
            return self.construct_drawing(ns, args, at);
        }
        let Some((first, rest)) = args.split_first() else {
            return Err(error(at, format!("{ns}{member} requires a handle")));
        };
        let (reg, owners) = self.drawing_reference(ns, first)?;
        if FAMILIES[family(ns).unwrap()].1 != self.objects.pool_type(owners.first()) {
            return Err(error(
                first.span(),
                format!("Expected {ns} handle for {ns}{member}"),
            ));
        }
        self.drawing_method(ns, member, reg, rest, at)
    }

    pub(in super::super) fn handle_method(
        &mut self,
        member: &str,
        reg: super::Reg,
        args: &[Expr],
        at: Span,
    ) -> Result<Binding, FormulaError> {
        let Scalar::Handle(owners) = self.scalars.get(reg) else {
            unreachable!()
        };
        let kind = self.objects.pool_type(owners.first());
        let ns = FAMILIES.iter().find(|(_, k)| *k == kind).unwrap().0;
        self.drawing_method(ns, member, reg, args, at)
    }

    fn drawing_method(
        &mut self,
        ns: &str,
        member: &str,
        reg: super::Reg,
        args: &[Expr],
        at: Span,
    ) -> Result<Binding, FormulaError> {
        self.with_port_args(|c, saved| {
            let id = c.port_arg(Binding::Series(reg), saved, at);
            if member == ".COPY" && args.is_empty() {
                return c.copy_drawing(reg, at).map(Binding::Series);
            }
            if let Some(field) = member.strip_prefix(".GET_") {
                let r = match (field, args) {
                    ("PRICE", [x]) if ns == "LINE" => {
                        c.read_drawing("LINEPRICE", &[id, x.clone()], at)
                    }
                    (_, []) => c.read_drawing("GETOBJ", &[id, Expr::Ident(field.into(), at)], at),
                    _ => Err(error(at, "Wrong number of arguments for drawing getter")),
                }?;
                return Ok(Binding::Series(r));
            }
            let mut out = vec![id, Expr::Ident("TRUE".into(), at)];
            let command = match (member, args) {
                (".DELETE", []) => "DELOBJ",
                (".CELL", [col, row, tail @ ..]) if ns == "TABLE" => {
                    out.extend([col.clone(), row.clone()]);
                    append_options(
                        &mut out,
                        ns,
                        &[
                            "TEXT",
                            "WIDTH",
                            "HEIGHT",
                            "TEXT_COLOR",
                            "TEXT_HALIGN",
                            "TEXT_VALIGN",
                            "TEXT_SIZE",
                            "BGCOLOR",
                            "TOOLTIP",
                            "TEXT_FONT_FAMILY",
                            "TEXT_FORMATTING",
                        ],
                        tail,
                    )?;
                    "TABLECELL"
                }
                (".MERGE_CELLS", [_, _, _, _]) if ns == "TABLE" => {
                    out.extend_from_slice(args);
                    "MERGECELLS"
                }
                (".CLEAR", [_, _] | [_, _, _, _]) if ns == "TABLE" => {
                    out.extend_from_slice(args);
                    "CLEARCELLS"
                }
                (op, [col, row, value]) if ns == "TABLE" && op.starts_with(".CELL_SET_") => {
                    out.extend([col.clone(), row.clone(), named(&op[10..], value.clone())]);
                    "SETCELL"
                }
                (op, _) if op.starts_with(".SET_") => {
                    let field = &op[5..];
                    let fields: &[&str] = match (ns, field) {
                        ("BOX", "LEFTTOP") => &["LEFT", "TOP"],
                        ("BOX", "RIGHTBOTTOM") => &["RIGHT", "BOTTOM"],
                        ("BOX", "XLOC") => &["LEFT", "RIGHT", "XLOC"],
                        ("LINE", "XY1") => &["X1", "Y1"],
                        ("LINE", "XY2") => &["X2", "Y2"],
                        ("LINE", "XLOC") => &["X1", "X2", "XLOC"],
                        ("LABEL", "XY") => &["X", "Y"],
                        ("LABEL", "XLOC") => &["X", "XLOC"],
                        _ => std::slice::from_ref(&field),
                    };
                    if fields.len() != args.len() {
                        return Err(error(
                            at,
                            format!("{ns}{op} expects {} values", fields.len()),
                        ));
                    }
                    for (key, arg) in fields.iter().zip(args) {
                        out.push(named(property(ns, key), arg.clone()));
                    }
                    if ns == "TABLE" {
                        "SETTABLE"
                    } else {
                        "SETOBJ"
                    }
                }
                _ => {
                    return Err(error(
                        at,
                        format!("Unknown {ns} method or invalid arguments for {member}"),
                    ))
                }
            };
            c.object_command(command, &out, at)?;
            Ok(Binding::Series(reg))
        })
    }
}

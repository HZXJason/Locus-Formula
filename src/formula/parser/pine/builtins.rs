//! Expansions written solely in the existing language. Function arguments
//! evaluate once, on the caller's clock, including inside requests.
use super::super::{lists::MAX_LIST_CAPACITY, strings, tokenize, LanguageMode};
use super::{error, Lower, Node, Result, K};

fn definition(name: &str) -> Option<&'static str> {
    Some(match name {
        // Bind Pine names through ordinary function layouts. This preserves
        // argument evaluation order, even when the caller reorders labels.
        "barssince" => "FN __pine_ta_barssince(condition) := BARSLAST(condition);",
        "valuewhen" => "FN __pine_ta_valuewhen(condition,source,occurrence) := VALUEWHEN(condition,source,occurrence);",
        "cum" => "FN __pine_ta_cum(source) := CUM(source);",
        "mom" => "FN __pine_ta_mom(source,length) := source-source[length];",
        "cmo" => {
            "FN __pine_ta_cmo(seriesArg, length) BEGIN \
            changeValue := seriesArg - seriesArg[1]; \
            upSum := SUM(MAX(changeValue, 0.0), length, TRUE); \
            downSum := SUM(MAX(-changeValue, 0.0), length, TRUE); \
            RETURN 100.0 * (upSum-downSum) / (upSum+downSum); END;"
        }
        "mfi" => {
            "FN __pine_ta_mfi(seriesArg, length) BEGIN \
            changeValue := seriesArg - seriesArg[1]; \
            posFlow := SUM(volume * (changeValue <= 0 ? 0.0 : seriesArg),length,TRUE); \
            negFlow := SUM(volume * (changeValue >= 0 ? 0.0 : seriesArg),length,TRUE); \
            RETURN 100.0 * posFlow / (posFlow+negFlow); END;"
        }
        "tsi" => {
            "FN __pine_ta_tsi(source,short_length,long_length) BEGIN \
            changeValue := source - source[1]; \
            numerator := ta.ema(ta.ema(changeValue,long_length),short_length); \
            denominator := ta.ema(ta.ema(ABS(changeValue),long_length),short_length); \
            RETURN numerator / denominator; END;"
        }
        "percentrank" => {
            "FN __pine_ta_percentrank(source,length) BEGIN \
            countBelow := 0.0; available := NOT ISNAN(source); \
            RUNTIME FOR k := 1 TO length DO \
                available := available AND NOT ISNAN(source[k]); \
                countBelow += source[k] <= source ? 1.0 : 0.0; \
            END; RETURN available AND length > 0 ? countBelow * 100.0 / length : NA; END;"
        }
        "median" => {
            "FN __pine_ta_median(source,SIMPLE INT length) BEGIN \
            VAR samples := LIST(FLOAT); \
            IF length < 1 OR length > 100000 THEN runtime.error(\"Invalid median length\"); END; \
            IF NOT ISNAN(source) THEN \
                IF samples.size() >= length THEN samples.shift(); END; \
                samples.push(source); \
            END; RETURN samples.size() == length ? samples.median() : NA; END;"
        }
        "alma" => {
            "FN __pine_ta_alma(seriesArg,length,offset,sigma,floorArg=FALSE) BEGIN \
            center := offset * (length - 1); center := floorArg ? FLOOR(center) : center; \
            spread := 1.0 * length / sigma; weight := 0.0; total := 0.0; \
            RUNTIME FOR k:=0 TO length-1 DO \
                w := EXP(-POW(k-center,2)/(2.0*spread*spread)); \
                weight += w; total += seriesArg[length-1-k]*w; \
            END; RETURN total / weight; END;"
        }
        "cog" => {
            "FN __pine_ta_cog(source,length) BEGIN \
            total := 0.0; weighted := 0.0; RUNTIME FOR k:=0 TO length-1 DO \
            total += source[k]; weighted += (k+1)*source[k]; END; \
            RETURN -weighted/total; END;"
        }
        "correlation" => {
            "FN __pine_ta_correlation(source1,source2,length) BEGIN \
            validPair := NOT ISNAN(source1) AND NOT ISNAN(source2); \
            a := validPair ? source1 : NA; b := validPair ? source2 : NA; \
            cov := ta.sma(a*b,length) - ta.sma(a,length) * ta.sma(b,length); \
            scale := ta.stdev(a,length)*ta.stdev(b,length); \
            RETURN cov / scale; END;"
        }
        "wpr" => {
            "FN __pine_ta_wpr(length) BEGIN \
            top := ta.highest(high,length); bottom := ta.lowest(low,length); \
            RETURN -100.0 * (top - close) / (top - bottom); END;"
        }
        "cci" => {
            "FN __pine_ta_cci(source,length) := \
            (source - ta.sma(source,length)) / (0.015 * AVEDEV(source,length,TRUE));"
        }
        "vwma" => {
            "FN __pine_ta_vwma(source,length) := \
            ta.sma(source * volume,length) / ta.sma(volume,length);"
        }
        "swma" => {
            "FN __pine_ta_swma(source) := \
            (source[3] + 2 * source[2] + 2 * source[1] + source) / 6.0;"
        }
        "hma" => {
            "FN __pine_ta_hma(source,length) := \
            ta.wma(2 * ta.wma(source,MAX(1,INT(length/2))) - ta.wma(source,length), \
            INT(ROUND(SQRT(length))));"
        }
        "bb" => {
            "FN __pine_ta_bb(seriesArg,length,mult) BEGIN \
            mid := ta.sma(seriesArg,length); dev := mult * ta.stdev(seriesArg,length); \
            RETURN [mid,mid+dev,mid-dev]; END;"
        }
        "bbw" => {
            "FN __pine_ta_bbw(seriesArg,length,mult) BEGIN \
            mid := ta.sma(seriesArg,length); dev := mult * ta.stdev(seriesArg,length); \
            RETURN ((mid+dev) - (mid-dev)) / mid; END;"
        }
        "rising" => "FN __pine_ta_rising(source,length) := source > ta.highest(source[1],length);",
        "falling" => "FN __pine_ta_falling(source,length) := source < ta.lowest(source[1],length);",
        "roc" => {
            "FN __pine_ta_roc(source,length) := 100 * (source-source[length]) / source[length];"
        }
        _ => return None,
    })
}

impl Lower {
    pub(super) fn helper(&mut self, namespace: &str, member: &Node) -> Result<bool> {
        let name = member.word();
        let def = match namespace {
            "ta" => definition(name),
            "math" if name == "sum" => {
                Some("FN __pine_math_sum(source,length) := SUM(source,length,TRUE);")
            }
            _ => None,
        };
        let Some(def) = def else {
            return Ok(false);
        };
        let key = format!("__pine_{namespace}_{name}");
        if self.helpers.insert(key.clone()) {
            let mut tokens = tokenize(def)?;
            tokens.pop(); // the main program owns EOF
            for mut token in tokens.drain(..) {
                if token.kind == K::Newline {
                    continue;
                }
                token.span = member.span;
                self.prefix.push(token)
            }
        }
        self.word(member.span, &key);
        Ok(true)
    }

    // Constant tooltip groups and option labels often span parenthesized
    // concatenations. Never freeze a name that can be reassigned later.
    pub(super) fn literal_text(&self, nodes: &[Node]) -> Option<String> {
        fn append(cx: &Lower, nodes: &[Node], text: &mut String) -> Option<()> {
            for piece in nodes.split(|n| n.is(K::Plus)) {
                let [value] = piece else { return None };
                if value.is(K::LParen) {
                    append(cx, &value.inner, text)?;
                    continue;
                }
                let value = if value.word().is_empty() {
                    &value.kind
                } else {
                    if cx.assigned.contains(value.word()) {
                        return None;
                    }
                    let b = cx.lookup(value.word())?;
                    if b.kind == super::Kind::Constant {
                        cx.constants.get(value.word())?
                    } else {
                        cx.literals.get(&b.target)?
                    }
                };
                let K::Str(s) = value else { return None };
                if text.len() + s.len() > super::MAX_FORMULA_SOURCE_BYTES {
                    return None;
                }
                text.push_str(s);
            }
            Some(())
        }
        let mut text = String::new();
        append(self, nodes, &mut text)?;
        Some(text)
    }

    // The INPUT schema expects a color literal, never a runtime register.
    // Only fold literal RGB/alpha components. Dynamic cases are diagnosed
    // by the regular input compiler instead of freezing a default value.
    pub(super) fn input_color(&self, v: &[Node]) -> Option<String> {
        if let [n] = v {
            if self.assigned.contains(n.word()) {
                return None;
            }
            let b = self.lookup(n.word())?;
            let value = if b.kind == super::Kind::Constant {
                self.constants.get(n.word())?
            } else {
                self.literals.get(&b.target)?
            };
            return match value {
                K::HexColor(hex) => Some(hex.clone()),
                _ => None,
            };
        }
        if let [ns, dot, field] = v {
            if ns.word() == "color" && dot.is(K::Dot) && self.lookup("color").is_none() {
                let mode = if self.v5 {
                    LanguageMode::PineV5
                } else {
                    LanguageMode::PineV6
                };
                return strings::constant(mode, &field.word().to_ascii_uppercase())
                    .map(str::to_owned);
            }
        }
        let [ns, dot, method, args] = v else {
            return None;
        };
        if ns.word() != "color" || !dot.is(K::Dot) || !args.is(K::LParen) {
            return None;
        }
        let values = Self::parts(&args.inner).collect::<Vec<_>>();
        let number = |v: &[Node]| match v {
            [n] => {
                if let K::Number(x, _) = n.kind {
                    Some(x)
                } else {
                    None
                }
            }
            _ => None,
        };
        let channel = |v: &[Node]| number(v).map(|x| x.clamp(0., 255.).round() as u8);
        let (rgb, transparency) = match (method.word(), values.as_slice()) {
            ("rgb", [r, g, b, t @ ..]) if t.len() <= 1 => {
                let (r, g, b) = (channel(r)?, channel(g)?, channel(b)?);
                (
                    format!("#{r:02x}{g:02x}{b:02x}"),
                    if t.is_empty() { 0. } else { number(t[0])? },
                )
            }
            ("new", [color, t]) => {
                let base = match *color {
                    [x] => match &x.kind {
                        K::HexColor(hex) => crate::formula::inputs::color(hex)?,
                        _ => self.input_color(color)?,
                    },
                    [c, d, field] if c.word() == "color" && d.is(K::Dot) => {
                        let mode = if self.v5 {
                            LanguageMode::PineV5
                        } else {
                            LanguageMode::PineV6
                        };
                        strings::constant(mode, &field.word().to_ascii_uppercase())?.into()
                    }
                    _ => self.input_color(color)?,
                };
                (base.get(..7)?.to_owned(), number(t)?)
            }
            _ => return None,
        };
        let alpha = ((100. - transparency.clamp(0., 100.)) * 255. / 100.).round() as u8;
        Some(format!("{rgb}{alpha:02x}"))
    }

    // Use a mutable LIST, not the immutable tuple used by INPUT options.
    // A var initializer must run just once, even if the list is cleared.
    pub(super) fn array_from(
        &mut self,
        args: &Node,
        var: &Node,
        target: &str,
        annotation: Option<&str>,
        persistent: bool,
    ) -> Result<()> {
        let at = var.span;
        let infer = |part: &[Node]| match part {
            [sign, n] if sign.is(K::Minus) || sign.is(K::Plus) => match n.kind {
                K::Number(_, float) => Some(if float { "float" } else { "int" }),
                _ => None,
            },
            [n] => match n.kind {
                K::Number(_, true) => Some("float"),
                K::Number(_, false) => Some("int"),
                K::HexColor(_) => Some("color"),
                K::Str(_) => Some("string"),
                _ if matches!(n.word(), "true" | "false") => Some("bool"),
                _ if matches!(n.word(), "open" | "high" | "low" | "close" | "volume") => {
                    Some("float")
                }
                _ => self.lookup(n.word()).and_then(|binding| binding.scalar),
            },
            [cast, args] if args.is(K::LParen) => {
                super::blocks::scalar_type(std::slice::from_ref(cast))
            }
            [c, d, member, ..] if c.word() == "color" && d.is(K::Dot) => {
                Some(if matches!(member.word(), "r" | "g" | "b" | "t") {
                    "float"
                } else {
                    "color"
                })
            }
            _ => None,
        };
        let element = annotation
            .or_else(|| {
                let mut types = Self::parts(&args.inner).map(infer);
                let first = types.next()??;
                Some(if first == "int" && types.any(|ty| ty == Some("float")) {
                    "float"
                } else {
                    first
                })
            })
            .ok_or_else(|| error(at, "Declare the array element type for array.from"))?;
        if persistent {
            self.word(at, "VAR")
        }
        self.word(at, target);
        self.put(at, K::ColonEq);
        self.word(at, "LIST");
        self.put(at, K::LParen);
        self.word(at, element);
        self.put(at, K::RParen);
        self.put(at, K::Semicolon);
        if persistent {
            self.word(at, "ONCE");
            self.word(at, "DO")
        }
        for part in Self::parts(&args.inner) {
            let n = part
                .first()
                .ok_or_else(|| error(at, "Expected an array element"))?;
            self.word(n.span, "PUSH");
            self.put(n.span, K::LParen);
            self.word(n.span, target);
            self.put(n.span, K::Comma);
            self.expr(part)?;
            self.put(n.span, K::RParen);
            self.put(n.span, K::Semicolon);
        }
        if persistent {
            self.word(args.end, "END")
        }
        Ok(())
    }

    pub(super) fn checked_list(&mut self, element: &str, at: super::Span) -> Result<()> {
        let key = format!("__pine_check_list_{element}");
        if array_scalar(element) && self.helpers.insert(key.clone()) {
            let mut tokens = tokenize(&format!("FN {key}(LIST<{element}> items) := items;"))?;
            tokens.pop();
            for t in &mut tokens {
                t.span = at;
            }
            self.prefix.extend(tokens);
        }
        self.word(at, &key);
        Ok(())
    }

    pub(super) fn matrix_new(&mut self, element: &Node, args: &Node) -> Result<()> {
        let at = args.span;
        if !matches!(
            element.word(),
            "int" | "float" | "bool" | "color" | "string"
        ) {
            return Err(error(element.span, "Unsupported Pine matrix element type"));
        }
        self.word(at, "MATRIX");
        self.put(at, K::LParen);
        self.emit(element);
        if !args.inner.is_empty() {
            let mut parts = [None; 3];
            for (j, arg) in Self::parts(&args.inner).enumerate() {
                let (key, v) = super::calls::named(arg);
                let position = match key {
                    None => j,
                    Some("rows") => 0,
                    Some("columns") => 1,
                    Some("initial_value") => 2,
                    _ => 3,
                };
                if position >= 3 || v.is_empty() || parts[position].replace(v).is_some() {
                    return Err(error(
                        at,
                        "Expected matrix rows, columns and optional initial value",
                    ));
                }
            }
            if parts[0].is_none() || parts[1].is_none() {
                return Err(error(at, "Expected matrix rows and columns"));
            }
            for value in parts.into_iter().flatten() {
                self.put(at, K::Comma);
                self.expr(value)?;
            }
        }
        self.put(at, K::Comma);
        self.word(at, "CAPACITY");
        self.put(at, K::ColonEq);
        self.put(
            at,
            K::Number(super::super::lists::MAX_MATRIX_CELLS as f64, false),
        );
        self.put(args.end, K::RParen);
        Ok(())
    }

    pub(super) fn array_new(&mut self, element: &str, args: &Node) -> Result<()> {
        let at = args.span;
        self.word(at, "LIST");
        self.put(at, K::LParen);
        self.word(at, element);
        if !args.inner.is_empty() {
            let mut size = None;
            let mut init = None;
            for (i, arg) in Self::parts(&args.inner).enumerate() {
                let (key, v) = super::calls::named(arg);
                let slot = match (key, i) {
                    (Some("size"), _) | (None, 0) => &mut size,
                    (Some("initial_value"), _) | (None, 1) => &mut init,
                    _ => return Err(error(at, "Expected array size and optional initial value")),
                };
                if v.is_empty() || slot.replace(v).is_some() {
                    return Err(error(at, "Invalid Pine array arguments"));
                }
            }
            let n = size.ok_or_else(|| error(at, "Missing Pine array size"))?;
            if matches!(n,[n] if matches!(n.kind,K::Number(x,_) if x<0. || x>MAX_LIST_CAPACITY as f64))
            {
                return Err(error(n[0].span, "Pine array size exceeds the list limit"));
            }
            if !matches!(n,[n] if n.is(K::Number(0.,false))) || init.is_some() {
                self.put(at, K::Comma);
                self.put(at, K::Number(MAX_LIST_CAPACITY as f64, false));
                self.put(at, K::Comma);
                self.expr(n)?;
                if let Some(x) = init {
                    self.put(at, K::Comma);
                    self.expr(x)?
                }
            }
        }
        self.put(args.end, K::RParen);
        Ok(())
    }
}

pub(super) fn array_scalar(element: &str) -> bool {
    matches!(
        element,
        "int"
            | "float"
            | "bool"
            | "color"
            | "string"
            | "box"
            | "line"
            | "label"
            | "table"
            | "linefill"
            | "polyline"
    )
}

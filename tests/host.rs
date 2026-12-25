use chrono::{TimeZone, Utc};
use locus_formula::{
    capabilities, classify_session,
    formula::{self, bound::BoundFormula},
    instantiate_custom_indicator,
    series::RevisableIndicator,
    Bar, Engine, EngineError, Limits, Market, Program, SessionKind,
};

fn at(i: i64, price: f64) -> Bar {
    Bar {
        time: i * 60_000,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: 0.,
    }
}

#[test]
fn rejected_work_and_interrupted_replay_are_recoverable() {
    let p = Program::compile("Middle:MA(C,3);Span:H-L;", &Default::default()).unwrap();
    let cost = p.compiled().instruction_count();
    let bars: Vec<_> = (0..1000).map(|i| at(i, 3.)).collect();
    assert!(matches!(
        p.with_limits(Limits {
            step: cost - 1,
            ..Default::default()
        }),
        Err(EngineError::Budget(_))
    ));
    for limits in [
        Limits {
            bars: 999,
            ..Default::default()
        },
        Limits {
            cells: 1999,
            ..Default::default()
        },
        Limits {
            work: cost as u64 * 999,
            ..Default::default()
        },
    ] {
        let mut e = p.with_limits(limits).unwrap();
        assert!(matches!(
            e.history(&bars, true),
            Err(EngineError::Budget(_))
        ));
        e.history(&bars[..3], true).unwrap();
        assert_eq!(e.health().committed_bars, 3);
    }
    let mut e = p
        .with_limits(Limits {
            work: cost as u64,
            ..Default::default()
        })
        .unwrap();
    e.update(&bars[0]).unwrap();
    assert!(matches!(e.update(&bars[0]), Err(EngineError::Budget(_))));
    e.reset();
    assert_eq!(e.work_used(), 0);
    assert!(e.close(&bars[0]).unwrap().is_some());
    let mut e = p.engine().unwrap();
    assert!(matches!(
        e.history_until(&bars, true, || true),
        Err(EngineError::Cancelled)
    ));
    assert_eq!(e.health().committed_bars, 0);
    assert_eq!(
        e.history(&bars, true).unwrap().last().unwrap().values[0],
        Some(3.)
    );
}

#[test]
fn malformed_sources_do_not_poison_later_compilation() {
    let deep = format!("A:{}C{};", "(".repeat(52), ")".repeat(52));
    let many = (0..256)
        .map(|i| format!("Column{i}:C;"))
        .collect::<String>();
    for source in [
        &" ".repeat(capabilities().source_bytes + 1),
        &deep,
        &many,
        "A:REF(C,10001);",
        "A:MA(C,2001);",
        "Shell: SYSTEM(1);",
        "X: REF(C,-2);",
        "X: SERIES(\"unbound\");",
    ] {
        assert!(
            Engine::new(source).is_err(),
            "{}",
            &source[..40.min(source.len())]
        );
    }
    let mut e = Engine::new("IF C > 9 THEN runtime.error(\"range\"); END;\nResult: C;").unwrap();
    let Err(EngineError::Runtime(r)) = e.history(&[at(0, 7.), at(1, 10.)], true) else {
        panic!("expected runtime diagnostic")
    };
    assert_eq!(r.bar_index, 1);
    assert_eq!(r.error.line, 1);
    assert_eq!(e.health().committed_bars, 0);
    assert_eq!(e.close(&at(0, 6.)).unwrap().unwrap().values, [Some(6.)]);
}

#[test]
fn simultaneous_instances_share_instructions_only() {
    let p = Program::compile("A: EMA(C,8); B: SUM(V,0);", &Default::default()).unwrap();
    let threads: Vec<_> = (1..=6)
        .map(|i| {
            let p = p.clone();
            std::thread::spawn(move || {
                let mut e = p.engine().unwrap();
                for j in 0..10_000 {
                    let price = i as f64;
                    e.update(&at(j, 100. + price)).unwrap();
                    let row = e.close(&at(j, price)).unwrap().unwrap();
                    assert_eq!(row.values, [Some(price), Some(0.)]);
                }
                assert_eq!(e.health().committed_bars, 10_000);
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn gaps_flat_prices_extremes_and_missing_values() {
    for price in [0., 1e-13, 42., 1e15] {
        let bars: Vec<_> = [1, 2, 3, 10, 1441, 4325]
            .into_iter()
            .map(|i| at(i, price))
            .collect();
        let mut e = Engine::new("Flat:RSI(C,3); Range:ATR(3); Lag:REF(C,1); Gap:C/V;").unwrap();
        assert!(e.history(&[], true).unwrap().is_empty());
        assert_eq!(
            e.history(&bars[..1], true).unwrap()[0].values,
            [None, None, None, None]
        );
        let rows = e.history(&bars, true).unwrap();
        assert_eq!(rows[5].values, [Some(50.), Some(0.), Some(price), None]);
    }
}

#[test]
fn corrections_replay_from_the_right_checkpoint() {
    let src = "Trend:EMA(C,2);";
    let (_, kernel) = instantiate_custom_indicator("example", src, &Default::default()).unwrap();
    let mut bars: Vec<_> = (1..=6).map(|i| at(i, i as f64)).collect();
    let mut revisable = RevisableIndicator::new(Box::new(kernel), &bars, 4);
    assert!(revisable.update(at(1, 8.), true).is_none());
    bars[3] = at(4, 42.);
    let (point, _) = revisable.update(bars[3], true).unwrap();
    let mut fresh = Engine::new(src).unwrap();
    let last = fresh.history(&bars, false).unwrap().pop().unwrap();
    assert_eq!(last.values, [Some(point.as_slice()[0])]);
    assert!(revisable.update(bars[3], true).is_none());
}

#[test]
fn named_inputs_and_market_clocks() {
    let mut f = BoundFormula::new(
        r#"Delta: C - SERIES("baseline");"#,
        &Default::default(),
        &["baseline"],
    )
    .unwrap();
    assert!(f.commit(&at(0, 3.), &[]).is_err());
    assert_eq!(f.preview(&at(0, 3.), &[1.]).unwrap().as_slice()[0], 2.);
    assert_eq!(f.commit(&at(0, 3.), &[2.]).unwrap().as_slice()[0], 1.);
    let t = |month, day, hour| {
        Utc.with_ymd_and_hms(2025, month, day, hour, 30, 0)
            .unwrap()
            .timestamp_millis()
    };
    assert_eq!(classify_session(Market::Us, t(3, 7, 13)), SessionKind::Pre);
    assert_eq!(
        classify_session(Market::Us, t(3, 10, 13)),
        SessionKind::Regular
    );
    assert_eq!(
        classify_session(Market::Cn, t(3, 10, 4)),
        SessionKind::LunchBreak
    );
    assert_eq!(
        classify_session(Market::Crypto, t(3, 9, 4)),
        SessionKind::Continuous
    );
}

#[test]
fn pine_subset_and_diagnostics() {
    let src = r#"//@version=6
indicator("Rolling pair")
var q = array.new_float(0)
array.push(q, close)
if array.size(q) > 2
    array.shift(q)
acc = 0.0
for item in q
    acc += item
plot(acc)
"#;
    let mut e = Engine::new(src).unwrap();
    assert_eq!(
        e.history(&[at(0, 1.), at(1, 2.), at(2, 6.)], true).unwrap()[2].values,
        [Some(8.)]
    );
    let v5 = "//@version=5\nindicator('Delta')\nplot(close - open)";
    assert_eq!(
        Engine::new(v5)
            .unwrap()
            .close(&at(0, 1.))
            .unwrap()
            .unwrap()
            .values,
        [Some(0.)]
    );
    for bad in [
        "//@version=6\nstrategy('orders')\nstrategy.entry('a',strategy.long)",
        "//@version=4\nstudy('old')\nplot(close)",
        "//@version=6\nindicator('missing')\nimport Example/Absent/2 as f\nplot(f.k(close))",
    ] {
        assert!(!formula::validate_formula(bad).valid);
    }
}

#[test]
fn venue_and_month_select_a_calendar_without_a_provider_catalog() {
    use locus_formula::calendar::FuturesHours;
    let schedule = |symbol: &str| FuturesHours::for_symbol(&symbol.parse().unwrap());
    assert_eq!(schedule("US:CBOT:ZCK26"), FuturesHours::Grain);
    assert_eq!(schedule("US:CBOT:ZC"), FuturesHours::Grain);
    assert_eq!(schedule("US:ICE:SBK2027"), FuturesHours::IceDay(210, 780));
    assert_eq!(schedule("US:ICE:CTZ7"), FuturesHours::IceCotton);
    assert_eq!(schedule("US:CME:ESU26"), FuturesHours::Globex);
}

#[test]
fn an_early_runtime_fault_stops_replay_and_preserves_the_first_error() {
    let mut e = Engine::new(r#"IF C > 9 THEN runtime.error("range"); END; Value:C;"#).unwrap();
    let data: Vec<_> = (0..16_384).map(|i| at(i, 10.)).collect();
    let polls = std::cell::Cell::new(0);
    let result = e.history_until(&data, true, || {
        polls.set(polls.get() + 1);
        false
    });
    let Err(EngineError::Runtime(fault)) = result else {
        panic!("expected the original runtime error")
    };
    assert_eq!((fault.bar_index, fault.time), (0, 0));
    assert!(polls.get() < 4, "the fault should stop later chunks");
    assert_eq!(e.health().committed_bars, 0);
    assert_eq!(e.work_used(), 0);
    assert_eq!(e.close(&at(0, 8.)).unwrap().unwrap().values, [Some(8.)]);
}

#[test]
fn time_bounds_admit_local_calendar_conversion_and_reject_outliers() {
    let mut e = Engine::new("Result:C;").unwrap();
    for time in [Bar::MIN_TIME_MS, Bar::MAX_TIME_MS] {
        let b = Bar { time, ..at(0, 1.) };
        assert_eq!(e.history(&[b], true).unwrap()[0].time, time);
        let utc = Utc.timestamp_millis_opt(time).single().unwrap();
        for seconds in [-86_399, 86_399] {
            let zone = chrono::FixedOffset::east_opt(seconds).unwrap();
            let _ = utc.with_timezone(&zone).naive_local();
        }
    }
    for time in [Bar::MIN_TIME_MS - 1, Bar::MAX_TIME_MS + 1] {
        let b = Bar { time, ..at(0, 1.) };
        assert!(matches!(
            e.history(&[b], true),
            Err(EngineError::InvalidBar(_))
        ));
        assert!(matches!(e.update(&b), Err(EngineError::InvalidBar(_))));
        assert!(matches!(e.close(&b), Err(EngineError::InvalidBar(_))));
    }
    assert_eq!(e.health().committed_bars, 1);
}

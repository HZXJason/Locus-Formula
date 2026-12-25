use locus_formula::{validate_formula, Bar, Engine, EngineError, Inputs};
use serde_json::json;

const SOURCE: &str = include_str!("../examples/basic.locus");
fn bars() -> Vec<Bar> {
    [10., 12., 14., 13.]
        .into_iter()
        .enumerate()
        .map(|(i, close)| Bar {
            time: 1_735_689_600_000 + i as i64 * 60_000,
            open: close,
            high: close + 2.,
            low: close - 1.,
            close,
            volume: 1.,
        })
        .collect()
}

#[test]
fn schema_and_warmup_match_the_declared_outputs() {
    let meta = validate_formula(SOURCE);
    assert!(meta.valid);
    assert_eq!(meta.params[0].key, "n");
    let mut engine = Engine::new(SOURCE).unwrap();
    assert_eq!(engine.recommended_warmup(), meta.recommended_warmup);
    assert_eq!(
        engine
            .outputs()
            .iter()
            .map(|o| o.key.as_str())
            .collect::<Vec<_>>(),
        ["average", "spread"]
    );
    let rows = engine.history(&bars(), true).unwrap();
    assert_eq!(rows[0].values, [None, Some(3.)]);
    assert_eq!(rows[2].values, [Some(12.), Some(3.)]);
    assert_eq!(rows[3].values, [Some(13.), Some(3.)]);
}

#[test]
fn parameters_are_per_instance_and_checked() {
    let make =
        |key: &str, value| Engine::with_inputs(SOURCE, &Inputs::from([(key.to_owned(), value)]));
    let args = Inputs::from([("n".into(), json!(2))]);
    let plan = locus_formula::Program::compile(SOURCE, &args).unwrap();
    let same = locus_formula::Program::compile(SOURCE, &args).unwrap();
    assert!(std::ptr::eq(plan.compiled(), same.compiled()));
    let mut two = plan.engine().unwrap();
    let mut three = Engine::new(SOURCE).unwrap();
    assert_eq!(two.history(&bars(), true).unwrap()[1].values[0], Some(11.));
    assert_eq!(three.history(&bars(), true).unwrap()[1].values[0], None);
    assert!(matches!(
        make("N", json!(2)),
        Err(EngineError::UnknownInput(_))
    ));
    for v in [json!(0), json!(51), json!(2.4), json!("3"), json!(null)] {
        assert!(matches!(make("n", v), Err(EngineError::InvalidInput(_))));
    }
}

#[test]
fn revisions_do_not_double_count_and_closed_bars_are_final() {
    let bars = bars();
    let mut engine = Engine::new(SOURCE).unwrap();
    let expected = engine.history(&bars, true).unwrap();
    assert_eq!(engine.history(&bars[..3], false).unwrap(), expected[..3]);
    let mut changed = bars[2];
    changed.close += 1.;
    for _ in 0..4 {
        assert_eq!(
            engine.update(&changed).unwrap().unwrap().values[0],
            Some(37. / 3.)
        );
    }
    assert_eq!(engine.close(&bars[2]).unwrap().unwrap(), expected[2]);
    assert_eq!(engine.close(&bars[2]).unwrap(), None);
    assert_eq!(engine.update(&bars[1]).unwrap(), None);
    assert_eq!(engine.close(&bars[3]).unwrap().unwrap(), expected[3]);
}

#[test]
fn new_preview_commits_pending_once_and_replay_resets_state() {
    let bars = bars();
    let mut engine = Engine::new(SOURCE).unwrap();
    let expected = engine.history(&bars, true).unwrap();
    engine.history(&[], true).unwrap();
    for (&bar, row) in bars.iter().zip(&expected) {
        assert_eq!(engine.update(&bar).unwrap().as_ref(), Some(row));
    }
    assert_eq!(engine.close(&bars[2]).unwrap(), None);
    assert_eq!(engine.close(&bars[3]).unwrap().unwrap(), expected[3]);
    assert_eq!(engine.history(&bars, true).unwrap(), expected);
}

#[test]
fn invalid_history_does_not_replace_good_state() {
    let bars = bars();
    let mut engine = Engine::new(SOURCE).unwrap();
    engine.history(&bars[..2], true).unwrap();
    for input in [[bars[0], bars[0]], [bars[2], bars[1]]] {
        assert!(matches!(
            engine.history(&input, true),
            Err(EngineError::Order(_))
        ));
    }
    let bar = bars[2];
    for b in [
        Bar { low: 16., ..bar },
        Bar { volume: -1., ..bar },
        Bar {
            close: f64::NAN,
            ..bar
        },
        Bar {
            time: i64::MAX,
            ..bar
        },
        Bar {
            volume: f64::NAN,
            ..bar
        },
    ] {
        assert!(matches!(
            engine.history(&[b], true),
            Err(EngineError::InvalidBar(_))
        ));
        assert!(matches!(engine.close(&b), Err(EngineError::InvalidBar(_))));
        assert!(matches!(engine.update(&b), Err(EngineError::InvalidBar(_))));
    }
    assert_eq!(engine.close(&bar).unwrap().unwrap().values[0], Some(12.));
}

#[test]
fn missing_clock_and_syntax_are_reported_separately() {
    let src = r#"Value: REQUEST("","5",C);"#;
    assert!(validate_formula(src).valid);
    assert!(matches!(Engine::new(src), Err(EngineError::Compile(_))));
    let err = validate_formula("Ok: C;\nBad: C + ;").error.unwrap();
    assert_eq!(err.line, 2);
    assert!(err.column > 1);
}

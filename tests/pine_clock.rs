use locus_formula::{
    formula::request::{Bucket, Source},
    Bar, Engine, FormulaStreamingIndicator, Program, SessionKind, Timeframe,
};

#[test]
fn native_pine_live_request_and_confirmed_dsl_have_distinct_clocks() {
    let pine = "//@version=6\nindicator(\"Higher\")\nplot(request.security(syminfo.tickerid, \"5\", close))";
    let dsl = r#"Closed: REQUEST("", "5", C);"#;
    let chart = "CRYPTO:TEST:A".parse().unwrap();
    let bind = |source: &str| {
        let p = Program::compile(source, &Default::default()).unwrap();
        let (spec, ir) = p.parts();
        Engine::from_kernel(
            FormulaStreamingIndicator::with_chart_session(
                spec,
                ir,
                Some((&chart, Timeframe::M1)),
                Some(SessionKind::Continuous),
                &|target| {
                    assert_eq!(target.timeframe, Some(Timeframe::M5));
                    Ok(Source::chart(Timeframe::M1, |t| {
                        let start = t.div_euclid(300000) * 300000;
                        Some(Bucket {
                            start,
                            end: start + 300000,
                            close: t + 60000,
                            next: t + 60000,
                        })
                    }))
                },
            )
            .unwrap(),
        )
        .unwrap()
    };
    let mut native = bind(pine);
    let mut confirmed = bind(dsl);
    let bars: Vec<Bar> = (0..10)
        .map(|i| {
            let price = 10. + i as f64;
            Bar {
                time: i * 60000,
                open: price,
                close: price,
                high: price,
                low: price,
                volume: 1.,
            }
        })
        .collect();
    let expected = confirmed.history(&bars, true).unwrap();
    assert_eq!(native.history(&bars, true).unwrap(), expected);
    native.reset();
    confirmed.reset();
    let mut prior = None;
    for (i, b) in bars.iter().enumerate() {
        assert_eq!(confirmed.update(b).unwrap().unwrap().values[0], prior);
        assert_eq!(native.update(b).unwrap().unwrap().values[0], Some(b.close));
        assert_eq!(native.close(b).unwrap().unwrap().values[0], Some(b.close));
        if i % 5 == 4 {
            prior = Some(b.close);
        }
        assert_eq!(confirmed.close(b).unwrap().as_ref(), Some(&expected[i]));
        assert_eq!(expected[i].values[0], prior);
    }
}

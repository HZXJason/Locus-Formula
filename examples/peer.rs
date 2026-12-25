//! A change published after the first decision can affect only later decisions.
use locus_formula::{
    formula::multi::{Change, ConfirmedBar, Field, Input, MultiSeriesFormula, SeriesKey},
    AdjustmentMode, Bar, SessionKind, Timeframe,
};

fn market(code: &str) -> SeriesKey {
    SeriesKey {
        symbol: format!("CRYPTO:DEMO:{code}").parse().unwrap(),
        provider: "synthetic".into(),
        session: Some(SessionKind::Continuous),
        adjustment: AdjustmentMode::None,
        timeframe: Timeframe::M1,
    }
}
fn sample(minute: i64, price: f64, delay: i64) -> ConfirmedBar {
    let time = minute * 60_000;
    let candle = Bar {
        time,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: 1.,
    };
    ConfirmedBar::new(
        candle,
        SessionKind::Continuous,
        time + 60_000,
        time + 60_000 + delay,
    )
    .unwrap()
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let main = market("A");
    let peer = market("B");
    let mut engine = MultiSeriesFormula::new(
        main.clone(),
        r#"Spread:C-SERIES("peer");"#,
        &Default::default(),
        vec![Input {
            name: "peer".into(),
            key: peer.clone(),
            field: Field::Close,
            max_age_ms: 120_000,
        }],
    )?;
    let first = engine.commit(&main, sample(0, 43., 0))?;
    assert!(first.point.as_slice()[0].is_nan());
    let published = sample(0, 40., 125);
    assert_eq!(engine.observe(&peer, published)?, Change::Advanced);
    assert_eq!(engine.observe(&peer, published)?, Change::Duplicate);
    let second = engine.commit(&main, sample(1, 44., 0))?;
    assert_eq!(
        engine.observe(&peer, sample(0, 41., 61_000))?,
        Change::Revised
    );
    let third = engine.commit(&main, sample(2, 45., 0))?;
    assert_eq!(second.point.as_slice()[0], 4.);
    assert_eq!(third.point.as_slice()[0], 4.);
    assert!(engine.commit(&main, sample(3, 47., 0))?.point.as_slice()[0].is_nan());
    println!(
        "Decision at {} ms: spread {}",
        second.decision_ms,
        second.point.as_slice()[0]
    );
    Ok(())
}

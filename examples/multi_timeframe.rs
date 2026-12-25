//! Feed one-minute bars into two clocks. Fixed UTC buckets apply ONLY to
//! this gapless synthetic stream. Supply actual session boundaries in a host.
use locus_formula::{
    formula::request::{Bucket, Source},
    prepare_custom_indicator, Bar, Engine, FormulaStreamingIndicator, SessionKind, SymbolId,
    Timeframe,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let chart: SymbolId = "CRYPTO:DEMO:A".parse()?;
    let step = Timeframe::M1.duration_ms();
    let width = Timeframe::M5.duration_ms();
    let source = r#"Local: C; Five: REQUEST("","5",C);"#;
    let (spec, program) = prepare_custom_indicator("clock-demo", source, &Default::default())?;
    let kernel = FormulaStreamingIndicator::with_chart_session(
        spec,
        program,
        Some((&chart, Timeframe::M1)),
        Some(SessionKind::Continuous),
        &|target| {
            if target.symbol_for(&chart)? != chart || target.timeframe != Some(Timeframe::M5) {
                return Err("This host supports only the chart's five-minute series".into());
            }
            Ok(Source::chart(Timeframe::M1, move |time| {
                let start = time.div_euclid(width) * width;
                Some(Bucket {
                    start,
                    end: start + width,
                    close: time + step,
                    next: time + step,
                })
            }))
        },
    )?;
    let mut engine = Engine::from_kernel(kernel)?;
    let bars: Vec<Bar> = (0..10)
        .map(|i| {
            let price = 10. + i as f64;
            Bar {
                time: 1_735_689_600_000 + i * step,
                open: price,
                high: price,
                low: price,
                close: price,
                volume: 1.,
            }
        })
        .collect();
    let rows = engine.history(&bars, true)?;
    for row in &rows {
        println!("{} {:?}", row.time, row.values);
    }
    assert_eq!(rows[4].values[1], Some(14.));
    assert_eq!(rows[9].values[1], Some(19.));
    Ok(())
}

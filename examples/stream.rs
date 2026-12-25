//! Replace the sample bars with your chart's candle events.
use locus_formula::{Bar, Engine};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = Engine::new("Mid: (H + L) / 2; Change: C - O;")?;
    let mut bar = Bar {
        time: 1_735_689_600_000,
        open: 10.,
        high: 12.,
        low: 9.,
        close: 11.,
        volume: 3.,
    };
    let history = engine.history(&[bar], true)?;
    println!("{} {:?}", engine.outputs()[0].key, history[0]);
    bar.time += 60_000;
    bar.close = 10.5;
    println!("preview {:?}", engine.update(&bar)?);
    bar.close = 10.75;
    println!("closed {:?}", engine.close(&bar)?);
    assert_eq!(engine.close(&bar)?, None);
    Ok(())
}

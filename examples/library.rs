//! A host controls which library versions are available. No automatic downloads.
use locus_formula::{formula::parser::pine, Bar, Engine};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let library = r#"//@version=6
library("Prices")
export midpoint(float a, float b) => (a + b) / 2.0
"#;
    let source = r#"//@version=6
indicator("Average price")
import Demo/Prices/1 as p
plot(p.midpoint(high, low), "Range center")
"#;
    assert!(Engine::new(source).is_err());
    let pin = pine::pin_library("Demo/Prices/1", library)?;
    let linked = pine::link(source, |path| {
        Ok((path == "Demo/Prices/1").then(|| pin.clone()))
    })?;
    let mut engine = Engine::new(&linked)?;
    let candle = Bar {
        time: 0,
        open: 11.,
        high: 14.,
        low: 10.,
        close: 13.,
        volume: 0.,
    };
    let point = engine.close(&candle)?.unwrap();
    assert_eq!(point.values, [Some(12.)]);
    println!("{} {:?}", engine.outputs()[0].label, point.values);
    Ok(())
}

//! Inspect chart geometry in memory. The host maps prices and times to pixels.
use locus_formula::{
    formula::scene::SceneTracker, Bar, FormulaStreamingIndicator, Program, StreamingIndicator,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = r#"//@version=6
indicator("Mark the spread", overlay = true)
plot(close)
label.new(bar_index, high, text = "Top")
"#;
    let program = Program::compile(source, &Default::default())?;
    let (spec, ir) = program.parts();
    let mut tracker = SceneTracker::new(ir.clone())?;
    let mut kernel = FormulaStreamingIndicator::new(spec, ir)?;
    let bar = Bar {
        time: 0,
        open: 1.,
        high: 4.,
        low: 1.,
        close: 2.,
        volume: 250.,
    };
    let preview = tracker.preview(&kernel.update_live(&bar))?;
    assert_eq!(preview.objects(0).count(), 1);
    assert_eq!(tracker.state().bars(), 0);
    let point = kernel.commit_bar(&bar);
    assert!(tracker.commit(&point)?);
    assert!(!tracker.commit(&point)?);
    assert_eq!(tracker.state().objects(0).count(), 1);
    println!("First drawing: {:?}", tracker.state().objects(0).next());
    Ok(())
}

//! One process per command so peak memory belongs to one case.
//! Run scripts/benchmark.py for the full matrix. No external market data.
use locus_formula::{
    formula::request::{Bucket, Source},
    Bar, Engine, FormulaStreamingIndicator, Program, SessionKind, Timeframe,
};
use serde_json::json;
use std::{hint::black_box, time::Instant};

fn candle(n: usize) -> Bar {
    let close = 100. + (n as f64 * 0.013).sin() + (n % 37) as f64 / 71.;
    Bar {
        time: 1_735_689_600_000 + n as i64 * 60000,
        open: close - 0.1,
        high: close + 1.,
        low: close - 1.,
        close,
        volume: (n % 41) as f64,
    }
}
fn run(program: &Program, clock: bool) -> Engine {
    if !clock {
        return program.engine().unwrap();
    }
    let symbol = "CRYPTO:DEMO:A".parse().unwrap();
    let (spec, ir) = program.parts();
    Engine::from_kernel(
        FormulaStreamingIndicator::with_chart_session(
            spec,
            ir,
            Some((&symbol, Timeframe::M1)),
            Some(SessionKind::Continuous),
            &|t| {
                assert_eq!(t.timeframe, Some(Timeframe::M5));
                Ok(Source::chart(Timeframe::M1, |ms| {
                    let start = ms.div_euclid(300_000) * 300_000;
                    Some(Bucket {
                        start,
                        end: start + 300_000,
                        close: ms + 60_000,
                        next: ms + 60_000,
                    })
                }))
            },
        )
        .unwrap(),
    )
    .unwrap()
}
fn measure<T>(op: impl FnOnce() -> T) -> (T, u64) {
    let t = Instant::now();
    let value = black_box(op());
    (value, t.elapsed().as_nanos() as u64)
}
fn stats(mut ns: Vec<u64>) -> serde_json::Value {
    ns.sort_unstable();
    json!({"n":ns.len(),"median":ns[ns.len()/2],"p95":ns[(ns.len()*95).div_ceil(100)-1],"samples":ns})
}
fn main() {
    let count = std::env::var("BARS")
        .map(|v| v.parse::<usize>().unwrap())
        .unwrap_or(10_000);
    let case = std::env::var("CASE").unwrap_or("multi".into());
    let src=match case.as_str(){
        "simple"=>"Fast: EMA(C,9);",
        "multi"=>"Fast: EMA(C,9); Slow: EMA(C,21);",
        "complex"=>"Fast:EMA(C,9);Slow:EMA(C,21);Momentum:RSI(C,14);Range:ATR(14);Upper:MA(C,20)+2*STDEV(C,20);LongCross:CROSS(Fast,Slow);",
        "clock"=>r#"Native:C; Closed5:REQUEST("","5",EMA(C,9));"#,
        _=>panic!("Unknown case"),
    };
    let compile = || Program::compile(black_box(src), &Default::default()).unwrap();
    let (first, first_compile) = measure(compile);
    let ops = first.compiled().instruction_count();
    drop(first);
    // No active Arc is retained across iterations of the compilation test.
    let compilation = stats((0..31).map(|_| measure(compile).1).collect());
    let program = compile();
    let build = || run(&program, case == "clock");
    let construction = stats((0..31).map(|_| measure(build).1).collect());
    let mut e = build();
    let bars: Vec<_> = (0..count).map(candle).collect();
    let mut times = Vec::new();
    for _ in 0..8 {
        let (out, ns) = measure(|| e.history(black_box(&bars), true).unwrap());
        assert_eq!(out.len(), count);
        black_box(out.last());
        times.push(ns);
    }
    let first_history = times.remove(0);
    let mut update = Vec::new();
    let mut replace = Vec::new();
    let mut close = Vec::new();
    // A five-minute EMA rolls only on the fifth close. Its preview
    // still shows the previously confirmed value, even on that fifth bar.
    let advance =
        |last: Option<f64>, bar: Bar| Some(last.map_or(bar.close, |v| 0.8 * v + 0.2 * bar.close));
    let mut higher = None;
    if case == "clock" {
        for i in (4..count).step_by(5) {
            higher = advance(higher, bars[i]);
        }
    }
    for i in count..count + 10001 {
        let bar = candle(i);
        let revision = Bar {
            close: bar.open,
            ..bar
        };
        let (x, a) = measure(|| e.update(&bar).unwrap().unwrap());
        let (_, b) = measure(|| e.update(&revision).unwrap().unwrap());
        let (y, c) = measure(|| e.close(&bar).unwrap().unwrap());
        if case == "clock" {
            let compare = |actual: Option<f64>, expected: Option<f64>| {
                assert!(
                    actual == expected
                        || actual
                            .zip(expected)
                            .is_some_and(|(a, b)| (a - b).abs() < 1e-10),
                    "Clock at {i}: got {actual:?}, expected {expected:?}"
                );
            };
            compare(x.values[1], higher);
            if i % 5 == 4 {
                higher = advance(higher, bar);
            }
            compare(y.values[1], higher);
        } else {
            assert_eq!(x, y);
        }
        if i > count {
            update.push(a);
            replace.push(b);
            close.push(c);
        }
    }
    assert_eq!(e.health().committed_bars, count + 10001);
    println!(
        "{}",
        json!({"case":case,"bars":count,"unit":"ns","ops":ops,"first_compile":first_compile,
        "compile":compilation,"instantiate":construction,"first_history":first_history,"history":stats(times),
        "update":short(update),"replace":short(replace),"close":short(close),"debug":cfg!(debug_assertions)})
    );
}
fn short(samples: Vec<u64>) -> serde_json::Value {
    let mut summary = stats(samples);
    summary.as_object_mut().unwrap().remove("samples");
    summary
}

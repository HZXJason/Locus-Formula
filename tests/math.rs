//! Scalar oracles intentionally rescan each finite window. No runtime helpers.
use locus_formula::{Bar, Engine};

fn sample(i: usize) -> Bar {
    let t = i as f64;
    let close = 72. + (t * 0.21).cos() * 6. + ((i * 17) % 9) as f64 * 0.34;
    Bar {
        time: 1_735_689_600_000 + i as i64 * 60_000,
        open: close - 0.25,
        high: close + 0.375,
        low: close - 0.3,
        close,
        volume: ((i * 13) % 113) as f64,
    }
}

fn filtered(xs: &[f64], alpha: f64, seed: usize) -> Vec<f64> {
    let mut out = vec![f64::NAN; seed - 1];
    out.push(xs[..seed].iter().sum::<f64>() / seed as f64);
    for x in &xs[seed..] {
        out.push((1. - alpha) * out.last().unwrap() + alpha * x);
    }
    out
}

#[test]
fn scalar_windows_recursive_seeds_and_transitions() {
    let source = "Simple:MA(C,14); Average:SMA(C,14); ExpAvg:EMA(C,14); Weighted:WMA(C,14);
        Osc:RSI(C,14); Difference:EMA(C,12)-EMA(C,26); Signal:EMA(Difference,9);
        Histogram:Difference-Signal; TrueRange:TR; Volatility:ATR(14);
        BandTop:Simple+2*STDEV(C,14); BandBottom:Simple-2*STDEV(C,14);
        Population:STDEV(C,14); Sample:STD(C,14); Peak:HHV(H,14); FloorPrice:LLV(L,14);
        Prior:REF(C,3); Total:SUM(C,14); Rising:CROSS(Difference,Signal); Falling:CROSSDOWN(Difference,Signal);
        WeightedPrice:SUM(C*V,0)/SUM(V,0); Smoothed:SMA(C,14,3); Seeded:EMA_SMA(C,14);";
    let mut engine = Engine::new(source).unwrap();
    let bars: Vec<_> = (0..2048).map(sample).collect();
    let xs: Vec<_> = bars.iter().map(|b| b.close).collect();
    let tr: Vec<_> = bars
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let prev = xs[i.saturating_sub(1)];
            b.high.max(prev) - b.low.min(prev)
        })
        .collect();
    let changes: Vec<_> = xs.windows(2).map(|w| w[1] - w[0]).collect();
    let gain = filtered(
        &changes.iter().map(|x| x.max(0.)).collect::<Vec<_>>(),
        1. / 14.,
        14,
    );
    let loss = filtered(
        &changes.iter().map(|x| (-x).max(0.)).collect::<Vec<_>>(),
        1. / 14.,
        14,
    );
    let atr = filtered(&tr, 1. / 14., 14);
    let ema = filtered(&xs, 2. / 15., 1);
    let tdx = filtered(&xs, 3. / 14., 1);
    let seeded = filtered(&xs, 2. / 15., 14);
    let diff: Vec<_> = filtered(&xs, 2. / 13., 1)
        .iter()
        .zip(filtered(&xs, 2. / 27., 1))
        .map(|(a, b)| a - b)
        .collect();
    let signal = filtered(&diff, 0.2, 1);
    let (mut vol, mut turnover, mut worst, mut cells, mut missing) = (0., 0., 0.0_f64, 0, 0);
    let history = engine.history(&bars, true).unwrap();
    assert_eq!(history.len(), bars.len());
    for (i, row) in history.iter().enumerate() {
        let b = bars[i];
        let (mut sum, mut ma, mut pop, mut wma, mut rsi) =
            (f64::NAN, f64::NAN, f64::NAN, f64::NAN, f64::NAN);
        if i >= 13 {
            let win = &xs[i - 13..=i];
            sum = win.iter().sum();
            ma = sum / 14.;
            pop = (win.iter().map(|x| (x - ma).powi(2)).sum::<f64>() / 14.).sqrt();
            wma = win
                .iter()
                .enumerate()
                .map(|(j, v)| v * (j + 1) as f64)
                .sum::<f64>()
                / 105.;
        }
        // Extrema use all available values, including a short prefix.
        let high = bars[i.saturating_sub(13)..=i]
            .iter()
            .map(|b| b.high)
            .fold(f64::NEG_INFINITY, f64::max);
        let low = bars[i.saturating_sub(13)..=i]
            .iter()
            .map(|b| b.low)
            .fold(f64::INFINITY, f64::min);
        if i >= 14 {
            rsi = 100. * gain[i - 1] / (gain[i - 1] + loss[i - 1]);
        }
        vol += b.volume;
        turnover += b.close * b.volume;
        let up = i > 0 && diff[i - 1] <= signal[i - 1] && diff[i] > signal[i];
        let down = i > 0 && diff[i - 1] >= signal[i - 1] && diff[i] < signal[i];
        let want = [
            ma,
            ma,
            ema[i],
            wma,
            rsi,
            diff[i],
            signal[i],
            diff[i] - signal[i],
            tr[i],
            atr[i],
            ma + 2. * pop,
            ma - 2. * pop,
            pop,
            pop * (14_f64 / 13.).sqrt(),
            high,
            low,
            if i >= 3 { xs[i - 3] } else { f64::NAN },
            sum,
            f64::from(up),
            f64::from(down),
            turnover / vol,
            tdx[i],
            seeded[i],
        ];
        assert_eq!(row.values.len(), want.len());
        for (slot, (actual, expected)) in row.values.iter().zip(want).enumerate() {
            cells += 1;
            let key = &engine.outputs()[slot].key;
            if expected.is_nan() {
                assert!(actual.is_none(), "{key} at {i}: {actual:?}");
                missing += 1;
                continue;
            }
            let error = (actual.unwrap_or(f64::NAN) - expected).abs();
            worst = worst.max(error);
            assert!(error <= 1e-9, "{key} at {i}: {actual:?} vs {expected}");
        }
    }
    eprintln!("scalar oracle: cells={cells}, missing={missing}, max_abs={worst:e}");
}

#[test]
fn anchored_vwap_resets_without_inventing_weight() {
    let mut e = Engine::new("MODE PINE_V6; AvgPrice:ta.vwap(C,BAR_INDEX%31=0);").unwrap();
    let bars: Vec<_> = (0..220).map(sample).collect();
    for (i, row) in e.history(&bars, true).unwrap().iter().enumerate() {
        let group = &bars[i / 31 * 31..=i];
        let weight = group.iter().map(|b| b.volume).sum::<f64>();
        let value = group.iter().map(|b| b.volume * b.close).sum::<f64>();
        if weight == 0. {
            assert_eq!(row.values, [None]);
        } else {
            assert!((row.values[0].unwrap() - value / weight).abs() < 1e-10);
        }
    }
}

#[test]
fn runnable_recipes() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/formulas");
    let bars: Vec<_> = (0..300).map(sample).collect();
    let mut count = 0;
    for file in std::fs::read_dir(dir).unwrap() {
        let path = file.unwrap().path();
        if !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("locus" | "pine")
        ) {
            continue;
        }
        let mut engine = Engine::new(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let rows = engine.history(&bars, true).unwrap();
        assert_eq!(rows.len(), bars.len());
        assert!(
            rows.last().unwrap().values.iter().all(Option::is_some),
            "{}",
            path.display()
        );
        engine.reset();
        for (closed, expected) in bars.iter().zip(&rows) {
            engine.update(closed).unwrap();
            assert_eq!(
                engine.close(closed).unwrap().as_ref(),
                Some(expected),
                "{}",
                path.display()
            );
        }
        count += 1;
    }
    assert!(count >= 10);
}

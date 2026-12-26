use chrono::{TimeZone, Utc};
use locus_formula::{
    calendar::buckets::{bucket_start, next_bar_time},
    capabilities, prepare_custom_indicator, validate_formula, Bar, Engine,
    FormulaStreamingIndicator, StreamingIndicator, Timeframe,
};

fn candle(time: i64, price: f64) -> Bar {
    Bar {
        time,
        open: price,
        high: price + 1.,
        low: price - 1.,
        close: price,
        volume: 2.,
    }
}

#[test]
fn clocks_close_short_intraday_and_year_end_bars_before_advancing() {
    let utc = |y, m, d, h| {
        Utc.with_ymd_and_hms(y, m, d, h, 0, 0)
            .unwrap()
            .timestamp_millis()
    };
    let asset = "CRYPTO:DEMO:TEST".parse().unwrap();
    let times = r#"Finish:time_close; Following:time("",bars_back:=-1); FollowingEnd:time_close("",bars_back:=-1);"#;
    for (interval, start, end, next) in [
        (
            "7h",
            utc(2026, 12, 26, 21),
            utc(2026, 12, 27, 0),
            utc(2026, 12, 27, 7),
        ),
        (
            "3d",
            utc(2025, 12, 30, 0),
            utc(2026, 1, 1, 0),
            utc(2026, 1, 4, 0),
        ),
        (
            "7d",
            utc(2024, 12, 30, 0),
            utc(2025, 1, 1, 0),
            utc(2025, 1, 8, 0),
        ),
        (
            "1w",
            utc(2024, 12, 30, 0),
            utc(2025, 1, 6, 0),
            utc(2025, 1, 13, 0),
        ),
        (
            "1h",
            utc(2026, 12, 26, 21),
            utc(2026, 12, 26, 22),
            utc(2026, 12, 26, 23),
        ),
    ] {
        let tf: Timeframe = interval.parse().unwrap();
        assert_eq!(bucket_start(end - 1, tf), start, "{interval}");
        assert_eq!(next_bar_time(start, tf), end);
        assert_eq!(bucket_start(end, tf), end);
        let (spec, code) = prepare_custom_indicator("clock", times, &Default::default()).unwrap();
        let mut stream =
            FormulaStreamingIndicator::with_chart(spec, code, Some((&asset, tf)), &|_| {
                Err("No peer data".into())
            })
            .unwrap();
        let history = stream.init(&[candle(start, 10.)]);
        assert_eq!(
            history[0].as_slice(),
            &[end as f64, end as f64, next as f64],
            "{interval}"
        );
    }
}

#[test]
fn large_formulas_respect_the_exact_instruction_ceiling() {
    assert_eq!(capabilities().limits.step, 131_072);
    let chain = format!("-H{}", "+L".repeat(65_535));
    let fits = validate_formula(&format!("Total:{chain};"));
    assert!(fits.valid, "{:?}", fits.error);
    assert_eq!(fits.capacity.unwrap().operations, 131_072);
    let over = validate_formula(&format!("Total:-{chain};"));
    assert!(!over.valid);
    assert!(over.error.unwrap().message.contains("131072"));
}

#[test]
fn endpoint_budget_is_opt_in_and_does_not_raise_the_history_budget() {
    let formula = r#"INDICATOR("Sum", strict_loop_budget:=true, max_last_bar_steps:=4000000);
        acc:=0.0;
        RUNTIME FOR i:=1 TO 100000 DO acc:=acc+H+L+C+V+O; END;
        Score:acc;"#;
    for bad in ["999999", "32000001", "1000000.5", "C"] {
        assert!(!validate_formula(&formula.replace("4000000", bad)).valid);
    }
    let a = candle(0, 3.);
    let mut stream = Engine::new(formula).unwrap();
    let predicted = stream.update(&a).unwrap().unwrap();
    assert_eq!(predicted.values, [Some(1_400_000.)]);
    assert_eq!(stream.close(&a).unwrap().unwrap(), predicted);
    assert_eq!(stream.history(&[a], true).unwrap(), [predicted]);
    assert!(stream.history(&[a, candle(60000, 4.)], true).is_err());
    let ordinary = formula.replace(", max_last_bar_steps:=4000000", "");
    assert!(Engine::new(&ordinary).unwrap().close(&a).is_err());
    let guarded = formula
        .replace("RUNTIME", "IF barstate.islast THEN RUNTIME")
        .replace("Score:acc;", "END; Score:acc;");
    let mut last = Engine::new(&guarded).unwrap();
    let rows = last.history(&[a, candle(60_000, 4.)], true).unwrap();
    assert_eq!(rows[0].values, [Some(0.)]);
    assert_eq!(rows[1].values, [Some(1_800_000.)]);
    let carried = format!("{formula} Before:REF(acc,1);");
    assert!(Engine::new(&carried).unwrap().close(&a).is_err());
}

#[test]
fn cash_periods_skip_nontrading_dates_and_shift_back_over_year_end() {
    use chrono::NaiveDate;
    use locus_formula::{calendar::day_periods::DayCalendar, model::Market};
    let date = |year, month, day| NaiveDate::from_ymd_opt(year, month, day).unwrap();
    let cash = DayCalendar::Cash(Market::Us);
    let first = date(2023, 1, 3);
    let period = cash.period(first, 4).unwrap();
    assert_eq!(period.first, first);
    assert_eq!(period.last, date(2023, 1, 6));
    assert_eq!(period.next, date(2023, 1, 9));
    let tail = cash.shift(first, 4, -1).unwrap();
    let previous = cash.period(tail, 4).unwrap();
    assert_eq!(previous.last, date(2022, 12, 30));
    assert_eq!(cash.shift(tail, 4, 1), Some(first));
    assert!(cash.period(first, 0).is_none());
}

#[test]
fn wide_program_keeps_committed_map_and_slice_values_during_previews() {
    let source = format!(
        "FN AddBlock(a,b):=a{}; Sum:=O; {}
        Prices:=MAP(INT,FLOAT,3); Prices.PUT(2,Sum);
        Samples:=LIST(FLOAT,3,ARRAY(C,Sum,V)); Middle:=Samples.SLICE(1,2);
        Price:Prices.GET(2); Prior:NZ(Prices[1].GET(2),0); PriorCopy:NZ(Middle[1].GET(0),0);",
        "+b".repeat(40),
        "Sum:=AddBlock(Sum,C);\n".repeat(1700)
    );
    let report = validate_formula(&source);
    assert!(report.valid, "{:?}", report.error);
    assert!(report.capacity.unwrap().operations > 65_535);
    let mut stream = Engine::new(&source).unwrap();
    let scale = 68_001.;
    stream.close(&candle(0, 2.)).unwrap();
    for price in [3., 7.] {
        let row = stream.update(&candle(60_000, price)).unwrap().unwrap();
        assert_eq!(
            row.values,
            [Some(price * scale), Some(2. * scale), Some(2. * scale)]
        );
    }
    stream.close(&candle(60_000, 6.)).unwrap();
    let row = stream.close(&candle(120_000, 9.)).unwrap().unwrap();
    assert_eq!(
        row.values,
        [Some(9. * scale), Some(6. * scale), Some(6. * scale)]
    );
}

#[test]
fn lower_timeframe_record_reserves_only_the_collection_storage_it_needs() {
    let source = r#"TYPE SampleSet(LIST(FLOAT,64) Points,LIST(FLOAT,64) Highs);
        FN Capture(X) BEGIN
          VAR A:=LIST(FLOAT,64); VAR B:=LIST(FLOAT,64);
          PUSH(A,X); PUSH(B,H); RETURN SampleSet(A,B);
        END;
        Fast:=REQUEST_LOWER("", "1", Capture(C));
        Slow:=REQUEST_LOWER("", "2", Capture(O));
        Mean:Fast.LAST().Points.AVG(); Top:Slow.LAST().Highs.AVG();"#;
    let report = validate_formula(source);
    assert!(report.valid, "{:?}", report.error);
    let bytes = report.capacity.unwrap().collection_bytes;
    assert!(
        bytes > 0 && bytes < 40 * 1024 * 1024,
        "reserved {bytes} bytes"
    );
    let too_large = validate_formula(&source.replace("FLOAT,64", "FLOAT,120"));
    assert!(too_large.error.unwrap().message.contains("KiB per copy"));
}

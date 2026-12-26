//! Collection IDs share numeric registers with scalar values. A map owns two
//! IDs, so pack 26 bits per component into an exactly representable f64 integer.
//! Storage and compilation budgets are independent of this encoding ceiling.

pub(crate) const MAX_RETAINED_IDENTITIES: usize = 262_144;
const BITS: u32 = 26;
const MASK: u64 = (1 << BITS) - 1;
const MAX_PAIR: u64 = (1 << (2 * BITS)) - 1;

const _: () = assert!(super::super::MAX_FORMULA_OPS + MAX_RETAINED_IDENTITIES < MASK as usize);

fn integer(value: f64, max: u64) -> Option<u64> {
    (value.is_finite() && value >= 0. && value <= max as f64 && value.fract() == 0.)
        .then_some(value as u64)
}

pub(crate) fn encode_map(keys: f64, values: f64) -> f64 {
    match (integer(keys, MASK), integer(values, MASK)) {
        (Some(keys), Some(values)) => (keys | (values << BITS)) as f64,
        _ => f64::NAN,
    }
}

pub(crate) fn decode_map(value: f64, high: bool) -> Option<u32> {
    integer(value, MAX_PAIR).map(|pair| (if high { pair >> BITS } else { pair & MASK }) as u32)
}

pub(crate) fn replace_map(value: f64, new: u32, high: bool) -> f64 {
    let Some(other) = decode_map(value, !high) else {
        return f64::NAN;
    };
    if high {
        encode_map(f64::from(other), f64::from(new))
    } else {
        encode_map(f64::from(new), f64::from(other))
    }
}

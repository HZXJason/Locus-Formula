//! A chart row may run several outer regions. Only completed regions publish
//! ordered edits. All entries share a byte and invocation budget for the bar.
use super::{Frame, IrOp};
use crate::formula::parser::{
    objects::{MAX_COMMANDS, MAX_PATH_BYTES},
    Repeat,
};
use std::io::{self, Write};

const MAX_EVENTS: usize = 10_000;
const PREFIX: &[u8] = b"LFE1:[";

#[derive(Default)]
pub(super) struct Events {
    packet: Vec<u8>,
    published: usize,
    count: usize,
    issued: usize,
}

impl Write for Events {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Leave room for the closing outer bracket.
        if self.published + self.packet.len() + bytes.len() >= MAX_PATH_BYTES {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.packet.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Events {
    pub(super) fn issue(&mut self, index: f64) -> f64 {
        // Every repeated constructor consumes a step. Reserve a separate range
        // per bar with room for all non-repeated sites as well.
        const STRIDE: usize = 1 << 20;
        const { assert!(super::STEPS_PER_BAR + MAX_COMMANDS < STRIDE) };
        self.issued += 1;
        if index >= (1u64 << 53) as f64 / STRIDE as f64 {
            return f64::NAN;
        }
        index * STRIDE as f64 + self.issued as f64
    }

    pub(super) fn record(
        &mut self,
        command: u16,
        ops: &[IrOp],
        regs: &[f64],
        text: &Frame<'_>,
    ) -> io::Result<()> {
        if self.count >= MAX_EVENTS {
            return Err(io::ErrorKind::WriteZero.into());
        }
        if self.packet.is_empty() {
            self.write_all(PREFIX)?;
        } else {
            self.write_all(b",")?;
        }
        self.count += 1;
        write!(self, "[{command}")?;
        for op in ops {
            let IrOp::Repeat(Repeat::Operand {
                value,
                text: is_text,
            }) = *op
            else {
                unreachable!("drawing layout")
            };
            let x = regs[usize::from(value)];
            self.write_all(b",")?;
            if is_text {
                serde_json::to_writer(&mut *self, &text.read(x))?;
            } else {
                // Nonfinite operands are transported as null.
                serde_json::to_writer(&mut *self, &x)?;
            }
        }
        self.write_all(b"]")
    }

    pub(super) fn finish(&mut self, ok: bool, text: &mut Frame<'_>) -> Option<f64> {
        if !ok || self.packet.is_empty() {
            self.packet.clear();
            return None;
        }
        self.packet.push(b']');
        self.published += self.packet.len();
        let s = std::str::from_utf8(&self.packet).expect("serialized drawing events");
        let result = text.store_geometry(s.into());
        self.packet.clear();
        result
    }
}

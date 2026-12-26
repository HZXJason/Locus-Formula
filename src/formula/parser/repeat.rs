//! Control markers for a contiguous, relocatable SSA region. All inputs
//! still point backwards. A Next stages its value until the end of the
//! iteration so a permutation of two Phi registers is a parallel copy.
use super::Reg;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum Repeat {
    Open {
        diagnostic: Option<(u32, u32)>,
        when: Option<Reg>,
        len: u32,
        writes: bool,
        map_keys: Option<Reg>,
    },
    // Issue also runs between regions, preserving creation order across
    // ordinary statements and repeated constructor calls.
    Issue {
        index: Reg,
        site: u32,
        stride: u32,
    },
    Draw {
        command: u32,
        when: Reg,
        fields: u16,
        line: u32,
        column: u32,
    },
    Operand {
        value: Reg,
        text: bool,
    },
    Phi(Reg),
    Check(Reg),
    Yield {
        when: Option<Reg>,
        value: Reg,
    },
    Next {
        target: Reg,
        value: Reg,
    },
    End {
        again: Option<Reg>,
        limit: u32,
    },
}

impl Repeat {
    pub(crate) fn inputs(&mut self, mut visit: impl FnMut(&mut Reg)) {
        match self {
            Self::Open { when, map_keys, .. } => {
                for v in [when, map_keys].into_iter().flatten() {
                    visit(v);
                }
            }
            Self::End { again: when, .. } => {
                if let Some(v) = when {
                    visit(v)
                }
            }
            Self::Issue { index: v, .. }
            | Self::Draw { when: v, .. }
            | Self::Operand { value: v, .. }
            | Self::Phi(v)
            | Self::Check(v) => visit(v),
            Self::Yield { when, value } => {
                if let Some(r) = when {
                    visit(r)
                }
                visit(value);
            }
            Self::Next { target, value } => {
                visit(target);
                visit(value);
            }
        }
    }
}

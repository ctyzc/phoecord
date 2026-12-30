//! The parts of the emoji collect step's search that read instructions, on macOS arm64. Read on
//! Stable 2.0.102170 and Canary 2.0.102275, whose builder, collect steps, converters and emoji id
//! helper are the ones of x86-64. The collect step gets its iterator in `x0`, as its return slot
//! is `x8`.

use std::collections::{BTreeMap, BTreeSet};

use super::{EmojiId, Loop, TRIGGERS, one_loop, one_reached};
use crate::{
    Found,
    arm64::{Insn, Reg, cond, decode_all},
    index::{Func, Index, Isa, Native, Op, Step, Value},
};

/// `brk #n`, where a path ends in a panic.
const fn traps(step: &Step) -> bool {
    matches!(step.native, Native::Arm64(Insn::Other(word)) if word & 0xFFE0_001F == 0xD420_0000)
}

/// Whether `step` only moves data, so that a test before it still decides a branch after it.
const fn keeps_flags(step: &Step) -> bool {
    matches!(
        step.op,
        Op::Move { .. }
            | Op::Imm { .. }
            | Op::Load { .. }
            | Op::LoadPair { .. }
            | Op::Store { .. }
            | Op::StorePair { .. }
    )
}

/// [`super::reached_on`] on arm64: `cmp w, trigger` with its `b.eq`, or the fall-through of its
/// `b.ne`.
pub(super) fn reached_on(build: &Func<'_>, trigger: u8, starts: &BTreeSet<usize>) -> Found<usize> {
    let steps = build.steps();
    let calls = build.calls_at().into_iter().collect::<BTreeMap<_, _>>();
    let at = steps
        .iter()
        .enumerate()
        .map(|(n, step)| (step.at, n))
        .collect::<BTreeMap<_, _>>();
    let tests = |step: &Step| match step.op {
        Op::Cmp { value, .. } => u8::try_from(value).ok().filter(|c| TRIGGERS.contains(c)),
        _ => None,
    };
    let mut reached = BTreeSet::new();
    for (n, step) in steps.iter().enumerate() {
        if tests(step) != Some(trigger) {
            continue;
        }
        let Some((branch_at, branch)) = steps
            .iter()
            .enumerate()
            .skip(n + 1)
            .take(3)
            .find(|(_, step)| !keeps_flags(step))
        else {
            continue;
        };
        let mut next = match branch.native {
            Native::Arm64(Insn::BCond {
                cond: cond::EQ,
                target,
            }) => at.get(&target).copied(),
            Native::Arm64(Insn::BCond { cond: cond::NE, .. }) => Some(branch_at + 1),
            _ => continue,
        };
        let mut seen = BTreeSet::new();
        while let Some(i) = next.filter(|&i| seen.insert(i)) {
            let Some(step) = steps.get(i) else {
                break;
            };
            if tests(step).is_some() || traps(step) {
                break;
            }
            if let Some(callee) = calls.get(&step.at).filter(|callee| starts.contains(callee)) {
                reached.insert(*callee);
                break;
            }
            next = match (step.op, step.native) {
                (Op::Jump(target), _) => at.get(&target).copied(),
                (Op::Ret, _) | (_, Native::Arm64(Insn::Br { .. })) => None,
                _ => Some(i + 1),
            };
        }
    }
    one_reached(reached, trigger)
}

/// What `func` calls directly. The emoji id helper is six instructions with no frame, which
/// [`Func::calls`] takes for an outlined stub and leaves out.
pub(super) fn called(func: &Func<'_>) -> Vec<usize> {
    func.steps()
        .iter()
        .filter_map(|step| match step.op {
            Op::Call(target) => Some(target),
            _ => None,
        })
        .collect()
}

/// The emoji id helper: `ldr w8, [x0, id]; ldr x1, [x0, id + 8]; ldrb w9, [x0, kind];
/// cmp w9, emoji; csel w0, wzr, w8, ne; ret`, an `Option<u64>` returned in `x0:x1`. The loads may
/// come in any order.
pub(super) fn emoji_id(ix: &Index<'_>, at: usize) -> Option<EmojiId> {
    const RESULT: Reg = 0;
    const VALUE: Reg = 1;
    /// `csel w0, wzr, w0, ne` and `csel w0, w0, wzr, eq`, less the register of the tag.
    const NONE_UNLESS: u32 = 0x1A80_13E0;
    const SOME_IF: u32 = 0x1A9F_0000;

    let code = decode_all(ix.image.read(at, 24)?, at)
        .map(|(_, insn)| insn)
        .collect::<Vec<_>>();
    let [
        loads @ ..,
        Insn::CmpImm {
            rn: kind_in, imm, ..
        },
        Insn::Other(csel),
        Insn::Ret,
    ] = &code[..]
    else {
        return None;
    };
    let field = |reg: Reg, width: usize| {
        loads.iter().find_map(|load| match *load {
            Insn::Load {
                rt,
                rn: RESULT,
                offset,
                size,
            } if rt == reg && size == width => Some(offset),
            _ => None,
        })
    };
    let tag = loads.iter().find_map(|load| match *load {
        Insn::Load { rt, size: 4, .. } => Some(rt),
        _ => None,
    })?;
    // A load into x0 would leave the later ones without the match.
    let selects = [
        NONE_UNLESS | u32::from(tag) << 16,
        SOME_IF | u32::from(tag) << 5,
    ];
    let id = field(tag, 4).filter(|_| tag != RESULT && selects.contains(csel))?;
    (field(VALUE, 8) == id.checked_add(8)).then_some(EmojiId {
        kind: field(*kind_in, 1)?,
        emoji: u8::try_from(*imm).ok()?,
        id,
    })
}

/// [`super::into_iter_loop`] on arm64, with the iterator in `x0` and in the register the function
/// keeps it in.
pub(super) fn into_iter_loop(collect: &Func<'_>) -> Option<Loop> {
    let steps = collect.steps();
    let mut iter = BTreeSet::from([Isa::Aarch64.slot_arg(0)?]);
    let mut fields = BTreeMap::new();
    for step in steps
        .iter()
        .take_while(|step| !matches!(step.op, Op::Call(_)))
    {
        match step.op {
            Op::Move { dst, src } if iter.contains(&src) => {
                iter.insert(dst);
                continue;
            }
            Op::Load {
                reg,
                base,
                offset,
                size: 8,
            } if iter.contains(&base) => {
                fields.insert(reg, usize::try_from(offset).ok()?);
            }
            Op::LoadPair {
                regs: [low, high],
                base,
                offset,
                size: 8,
            } if iter.contains(&base) => {
                let offset = usize::try_from(offset).ok()?;
                fields.insert(low, offset);
                fields.insert(high, offset + 8);
            }
            _ => {}
        }
        iter.retain(|&reg| step.writes >> reg & 1 == 0);
    }
    let mut loops = Vec::new();
    for step in &steps {
        let Native::Arm64(Insn::CmpReg { rn, rm, wide: true }) = step.native else {
            continue;
        };
        let (Some(&first), Some(&second)) = (fields.get(&rn), fields.get(&rm)) else {
            continue;
        };
        for (cursor, ptr, end) in [(rn, first, second), (rm, second, first)] {
            let written = steps.iter().any(|store| {
                matches!(store.op, Op::Store {
                    value: Value::Reg(reg),
                    base,
                    offset,
                    size: 8,
                } if reg == cursor && iter.contains(&base) && usize::try_from(offset) == Ok(ptr))
            });
            if written {
                loops.extend(steps.iter().filter_map(|add| match add.native {
                    Native::Arm64(Insn::AddImm { rd, rn, imm }) if rd == cursor && rn == cursor => {
                        Some(Loop {
                            ptr,
                            end,
                            stride: imm,
                        })
                    }
                    _ => None,
                }));
            }
        }
    }
    one_loop(loops)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;
    use crate::{
        image::{Format, FunctionStarts, Segment},
        index::test_image::{BASE, image},
    };

    const STARTS: usize = BASE + 0x1000;

    /// Reads `code`, whose functions start at the word numbers `funcs`, the first at 0.
    fn with<T>(code: &[u32], funcs: &[u8], read: impl Fn(&Index<'_>) -> T) -> T {
        let bytes = code.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut img = image(Format::MachO, bytes);
        let mut last = 0;
        // The first delta counts from a word before the code, as a zero ends the list.
        let mut deltas = vec![4];
        for &at in &funcs[1..] {
            deltas.push((at - last) * 4);
            last = at;
        }
        deltas.push(0);
        img.function_starts = Some(FunctionStarts::new(STARTS, deltas.len(), BASE - 4));
        img.segments.push(Segment {
            addr: STARTS,
            bytes: Cow::Owned(deltas),
            executable: false,
            writable: false,
        });
        read(&Index::new(&img, Isa::Aarch64))
    }

    /// The emoji id helper of Stable 2.0.102170.
    const HELPER: [u32; 6] = [
        0xB940_0008, // ldr w8, [x0]
        0xF940_0401, // ldr x1, [x0, #8]
        0x3944_A809, // ldrb w9, [x0, #0x12a]
        0x7100_153F, // cmp w9, #5
        0x1A88_13E0, // csel w0, wzr, w8, ne
        0xD65F_03C0, // ret
    ];

    fn helper(code: &[u32]) -> Option<EmojiId> {
        with(code, &[0], |ix| emoji_id(ix, BASE))
    }

    #[test]
    fn the_helper_gives_kind_emoji_and_id() {
        let found = Some(EmojiId {
            kind: 0x12a,
            emoji: 5,
            id: 0,
        });
        assert_eq!(helper(&HELPER), found);
        // The loads in another order, and `csel w0, w8, wzr, eq`.
        let mut other = HELPER;
        other.swap(0, 2);
        other[4] = 0x1A9F_0100;
        assert_eq!(helper(&other), found);
    }

    #[test]
    fn another_helper_shape_is_no_match() {
        let changed = |at: usize, word: u32| {
            let mut other = HELPER;
            other[at] = word;
            helper(&other)
        };
        // The id's value not right after its tag: ldr x1, [x0, #0x10].
        assert_eq!(changed(1, 0xF940_0801), None);
        // `eq`: every kind but the emoji one.
        assert_eq!(changed(4, 0x1A88_03E0), None);
        // The kind read off x1, not the match in x0.
        assert_eq!(changed(2, 0x3944_A829), None);
        // Another register compared.
        assert_eq!(changed(3, 0x7100_155F), None);
    }

    /// The loop of Stable 2.0.102170's collect step, less its body.
    const LOOP: [u32; 9] = [
        0xAA00_03F3, // mov x19, x0
        0xA941_6819, // ldp x25, x26, [x0, #0x10]
        0xA940_5815, // ldp x21, x22, [x0]
        0xEB1A_02DF, // cmp x22, x26
        0x9400_0000, // bl
        0x9104_C2D6, // add x22, x22, #0x130
        0xF900_0676, // str x22, [x19, #8]
        0xEB1A_02DF, // cmp x22, x26
        0xD65F_03C0, // ret
    ];

    fn read_loop(code: &[u32]) -> Option<Loop> {
        with(code, &[0], |ix| into_iter_loop(&ix.func(BASE).unwrap()))
    }

    #[test]
    fn the_loop_gives_cursor_end_and_stride() {
        assert_eq!(
            read_loop(&LOOP),
            Some(Loop {
                ptr: 8,
                end: 0x18,
                stride: 0x130
            })
        );
    }

    #[test]
    fn a_loop_that_never_writes_its_cursor_back_is_no_match() {
        let mut other = LOOP;
        other[6] = 0xF900_0A76; // str x22, [x19, #0x10]
        assert_eq!(read_loop(&other), None);
        let mut other = LOOP;
        other[6] = 0xF900_0696; // str x22, [x20, #8]
        assert_eq!(read_loop(&other), None);
    }

    const RET: u32 = 0xD65F_03C0;
    const NOP: u32 = 0xD503_201F;
    /// Where the collect steps are, in words: long enough not to be outlined stubs.
    const A: u8 = 12;
    const B: u8 = 20;

    /// The collect step a builder reaches on `trigger`: `#` branches to a call of B, `:` to a
    /// jump and then a call of A. `code` replaces words of the builder.
    fn collect_on(trigger: u8, code: &[(usize, u32)]) -> Found<usize> {
        let mut words = vec![
            0x7100_8F9F, // cmp w28, #0x23
            0x5400_0080, // b.eq the `#` arm
            0x7100_EB9F, // cmp w28, #0x3a
            0x5400_0080, // b.eq the `:` arm
            RET,
            0x9400_0000 | (u32::from(B) - 5), // the `#` arm
            RET,
            0x1400_0002, // the `:` arm
            0xD420_0020, // brk #1
            0x9400_0000 | (u32::from(A) - 9),
            RET,
            NOP,
        ];
        for &(at, word) in code {
            words[at] = word;
        }
        for _ in 0..2 {
            words.extend([NOP; 7]);
            words.push(RET);
        }
        let starts = [A, B].map(|at| BASE + 4 * usize::from(at));
        with(&words, &[0, A, B], |ix| {
            reached_on(&ix.func(BASE)?, trigger, &BTreeSet::from(starts))
        })
    }

    #[test]
    fn each_trigger_reaches_its_own_collect_step() {
        let at = |word: u8| Ok(BASE + 4 * usize::from(word));
        assert_eq!(collect_on(b':', &[]), at(A));
        assert_eq!(collect_on(b'#', &[]), at(B));
        assert!(collect_on(b'@', &[]).is_err());
        // The `:` arm is a panic.
        assert!(collect_on(b':', &[(7, 0xD420_0020)]).is_err());
    }

    /// Stable 2.0.102170 has a `str` between the two, and a `b.ne` past the trigger's own code.
    #[test]
    fn a_store_may_stand_between_a_trigger_test_and_its_branch() {
        let fall_through = [
            (3, 0xB900_2FFA), // str w26, [sp, #0x2c]
            (4, 0x5400_0041), // b.ne the ret at 6
            (5, 0x1400_0004), // b the call of A
        ];
        assert_eq!(
            collect_on(b':', &fall_through),
            Ok(BASE + 4 * usize::from(A))
        );
        // `subs` sets the flags the branch would read.
        let mut other = fall_through;
        other[0].1 = 0x7100_0400; // subs w0, w0, #1
        assert!(collect_on(b':', &other).is_err());
    }
}

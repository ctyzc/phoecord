//! The node ABI of the hover bar on macOS arm64 (P.96), read from the decoded steps as on System V.
//! The nodes are laid out as there. What differs is how they are handed over: a component comes
//! back through the slot in `x8`, so its constructor's own arguments start at `x0`.

use super::{COMPONENT_SIZE, STATE_MESSAGE};
use crate::{
    arm64::Insn,
    index::{Func, Index, Native, Op, Reg, Step, Value, flow},
    locate::favorite_media::returning_calls,
};

/// The slot a value returns through.
const SLOT: Reg = 8;
/// The bytes of a node with its two counts.
const NODE: u64 = 0x110;
/// A component's tag in the list of a node's children, and its fallback's when that is a node.
const COMPONENT: u64 = 10;
const FALLBACK_NODE: u64 = 5;
/// The largest component constructor or push: 0xc0 bytes on 2.0.102170.
const SMALL: usize = 0x140;

/// The node constructor and both name setters, `HoverBar::mount`, if both branches of the builder
/// and the child list are as the loader takes them.
pub(super) fn mount(
    ix: &Index<'_>,
    build: usize,
    wrap: usize,
    append: usize,
    set_id: usize,
) -> Option<[usize; 3]> {
    let wrapper = ix.func(wrap).ok()?;
    let calls = returning_calls(wrapper);
    let [new, name, test, ..] = calls[..] else {
        return None;
    };
    if test != set_id || name == set_id || calls.last() != Some(&append) {
        return None;
    }
    let branch = wrapper.callers().iter().find(|f| f.start != build)?.start;
    let builder = ix.func(build).ok()?;
    let goes_to_branch = builder
        .steps()
        .iter()
        .any(|s| matches!(s.op, Op::Jump(to) | Op::Call(to) if to == branch));
    let [_, push] = returning_calls(ix.func(append).ok()?)[..] else {
        return None;
    };
    (makes_a_node(ix, new)
        && reads_message(ix, build)
        && reads_message(ix, branch)
        && goes_to_branch
        && keeps_opacity(&wrapper)
        && grows_the_list(&ix.func(push).ok()?)
        && sets_id(&ix.func(set_id).ok()?)
        && marks_name(&ix.func(name).ok()?))
    .then_some([new, name, test])
}

/// The component constructor that takes a node as its fallback and the push of what it makes,
/// `HoverBar::node_component`. The client compiles several copies of either; the first stands for
/// them all, as they are read to do the same.
pub(super) fn component(ix: &Index<'_>, append: usize, name: usize) -> Option<[usize; 2]> {
    let common = returning_calls(ix.func(append).ok()?);
    let [_, child] = common[..] else {
        return None;
    };
    let push = small_callers(ix, child).find(|f| {
        // Moved into the frame, boxed, then exactly what `append` does.
        let steps = f.steps();
        let sets = |wanted: u64| {
            steps
                .iter()
                .any(|s| matches!(s.op, Op::Imm { value, .. } if value == wanted))
        };
        let calls = returning_calls(*f);
        calls.ends_with(&common)
            && calls.len() > common.len()
            && sets(COMPONENT_SIZE as u64)
            && sets(COMPONENT)
    })?;
    // The key is made as the node's name setter makes the name.
    let key = *ix.func(name).ok()?.calls().first()?;
    let make = small_callers(ix, key).find(|f| makes_component(f, key) && renders(ix, f.start))?;
    Some([make.start, push.start])
}

fn small_callers<'ix>(ix: &'ix Index<'_>, callee: usize) -> impl Iterator<Item = Func<'ix>> {
    ix.funcs(ix.call_sites(callee))
        .iter()
        .copied()
        .filter(|f| f.size() <= SMALL)
        .collect::<Vec<_>>()
        .into_iter()
}

/// What each register holds after `head`: the argument moved into it.
fn moved(head: &[Step]) -> impl Fn(Reg) -> Option<Reg> {
    let mut held: [Option<Reg>; 32] =
        std::array::from_fn(|r| (r <= usize::from(SLOT)).then_some(r as Reg));
    for step in head {
        let from = match step.op {
            Op::Move { dst, src } => Some((dst, held[usize::from(src)])),
            _ => None,
        };
        for reg in 0..31 {
            if step.writes & 1 << reg != 0 {
                held[reg] = None;
            }
        }
        if let Some((dst, value)) = from {
            held[usize::from(dst)] = value;
        }
    }
    move |reg| held[usize::from(reg)]
}

/// Whether `func` is `fn(key, key_len, data, vtable, node) -> component`: the closure's two words
/// at `+8`, the node boxed as the fallback at `+0x28`, no style and an empty list behind the key.
fn makes_component(func: &Func<'_>, key: usize) -> bool {
    let steps = func.steps();
    let Some(call) = steps.iter().position(flow::calls) else {
        return false;
    };
    let arg = moved(&steps[..call]);
    // The key's own words are still where they came.
    let key_first =
        steps[call].op == Op::Call(key) && steps[..call].iter().all(|s| s.writes & 0b11 == 0);
    let end = steps
        .iter()
        .position(|s| s.op == Op::Ret)
        .unwrap_or(steps.len());
    let Some(body) = steps.get(call..end) else {
        // It returns before it calls anything.
        return false;
    };
    let imm = |at: usize, reg: Reg| {
        body[..at]
            .iter()
            .rev()
            .find(|s| s.writes & 1 << reg != 0)
            .and_then(|s| match s.op {
                Op::Imm { value, .. } => Some(value),
                _ => None,
            })
    };
    let pair = |at: isize, first: &dyn Fn(usize, Reg) -> bool, second: Option<Reg>| {
        body.iter().enumerate().any(|(n, s)| {
            matches!(s.op, Op::StorePair { values: [a, b], base, offset, size: 8 }
                if offset == at && arg(base) == Some(SLOT) && first(n, a)
                    && second.map_or(b == 31, |wanted| arg(b) == Some(wanted)))
        })
    };
    let vtable = body.iter().any(|s| {
        matches!(s.op, Op::Store { value: Value::Reg(v), base, offset: 0x10, size: 8 }
            if arg(base) == Some(SLOT) && arg(v) == Some(3))
    });
    let unstyled = body.iter().enumerate().any(|(n, s)| {
        matches!(s.op, Op::Store { value: Value::Reg(v), base, offset: 0x140, size: 1 }
            if arg(base) == Some(SLOT) && imm(n, v) == Some(0xff))
    });
    key_first
        && pair(0, &|_, a| a == 31, Some(2))
        && vtable
        && pair(0x28, &|n, a| imm(n, a) == Some(FALLBACK_NODE), Some(4))
        && unstyled
        && pair(0x158, &|n, a| imm(n, a) == Some(8), None)
}

/// Whether a closure the client hands the constructor at `make` renders into the slot in `x8` with
/// its captures in `x0`: the sixth word of its vtable, as the loader's own has it.
fn renders(ix: &Index<'_>, make: usize) -> bool {
    const VTABLE: Reg = 3;
    const RENDER: usize = 40;
    ix.call_sites(make).into_iter().any(|site| {
        let Some(func) = ix.function(site) else {
            return false;
        };
        let steps = func.steps();
        let Some(at) = steps.iter().position(|s| s.at == site) else {
            return false;
        };
        let vtable = steps[..at]
            .iter()
            .rev()
            .find(|s| s.writes & 1 << VTABLE != 0);
        let Some(Op::Addr { target, .. }) = vtable.map(|s| s.op) else {
            return false;
        };
        let render = ix.image.read_usize(target + RENDER);
        render.and_then(|at| ix.func(at).ok()).is_some_and(|f| {
            let head = f.head(16);
            let keeps_slot = head
                .iter()
                .any(|s| matches!(s.op, Op::Move { src: SLOT, .. }));
            let reads_captures = head.iter().any(|s| {
                matches!(
                    s.op,
                    Op::Load { base: 0, .. } | Op::LoadPair { base: 0, .. }
                )
            });
            keeps_slot && reads_captures
        })
    })
}

/// Whether `func` takes nothing, tries its pool first and otherwise allocates a node.
fn makes_a_node(ix: &Index<'_>, func: usize) -> bool {
    let Ok(func) = ix.func(func) else {
        return false;
    };
    let steps = func.steps();
    let pooled = steps.iter().position(flow::calls).is_some_and(|call| {
        matches!(
            steps.get(call + 1).map(|s| s.native),
            Some(Native::Arm64(Insn::Cbz {
                rt: 0,
                nonzero: true,
                ..
            }))
        )
    });
    pooled
        && crate::locate::header::takes_nothing(ix, func.start)
        && steps.iter().any(|s| {
            matches!(
                s.op,
                Op::Imm {
                    reg: 0,
                    value: NODE
                }
            )
        })
}

/// Whether the builder at `start` opens by reading the message's id from its state.
fn reads_message(ix: &Index<'_>, start: usize) -> bool {
    ix.func(start).is_ok_and(|f| {
        f.head(24).iter().take_while(|s| !flow::calls(s)).any(|s| {
            matches!(
                s.op,
                Op::Load {
                    base: 0,
                    offset: STATE_MESSAGE,
                    size: 8,
                    ..
                }
            )
        })
    })
}

/// Whether `func` keeps its first float argument before it calls anything: `mov.16b v8, v0`.
fn keeps_opacity(func: &Func<'_>) -> bool {
    func.steps().iter().take_while(|s| !flow::calls(s)).any(
        |s| matches!(s.native, Native::Arm64(Insn::Other(word)) if word & !0x1F == 0x4EA0_1C00),
    )
}

/// Whether `push` puts its child, 32 bytes, into the list at `+0xb0` of the node: its length or
/// capacity is read at `+0xd0`, by a load that moves its base there, and the list is `0x20` below.
fn grows_the_list(push: &Func<'_>) -> bool {
    let steps = push.steps();
    let Some(end) = steps.iter().find_map(|s| match s.native {
        Native::Arm64(Insn::Writeback {
            rn,
            imm: 0xd0,
            load: true,
            ..
        }) => Some(rn),
        _ => None,
    }) else {
        return false;
    };
    let list = steps
        .iter()
        .any(|s| matches!(s.op, Op::Offset { base, offset: -0x20, .. } if base == end));
    // `add xd, xn, xm, lsl #5`.
    let child = steps.iter().any(|s| {
        matches!(s.native, Native::Arm64(Insn::Other(word)) if word & 0xFFE0_FC00 == 0x8B00_1400)
    });
    list && child
}

/// Whether `func(node, id, id_len)` sets the element id: both words at `+0x70` of the node's boxed
/// style (Stable 2.0.102170), or a tagged id built on the stack and moved whole to `+0x60` or, since
/// 2.0.102272, `+0xa0` (Canary).
fn sets_id(func: &Func<'_>) -> bool {
    let steps = func.steps();
    let call = steps.iter().position(flow::calls).unwrap_or(steps.len());
    let arg = moved(&steps[..call]);
    let words = |s: &Step, held: &dyn Fn(Reg) -> Option<Reg>| match s.op {
        Op::StorePair {
            values: [id, len],
            base,
            offset,
            size: 8,
        } if held(id) == Some(1) && held(len) == Some(2) => Some((base, offset)),
        _ => None,
    };
    let direct = steps[call..]
        .iter()
        .any(|s| words(s, &arg).is_some_and(|(base, at)| at == 0x70 && base != 31));
    let tagged = steps[..call].iter().any(|s| {
        words(s, &arg).is_some_and(|(base, at)| {
            base == 31
                && steps[..call].iter().any(|s| {
                    matches!(s.op, Op::Store { base: 31, offset, size: 1, .. } if offset == at - 8)
                })
        })
    }) && steps[call..].iter().any(|s| {
        matches!(
            s.op,
            Op::Offset {
                reg: 0,
                offset: 0x60 | 0xa0,
                ..
            }
        )
    });
    direct || tagged
}

/// Whether `func` clears the node's flag at `+0xfc` that tells its name is its own, as every setter
/// of a name does: loaded, masked and stored.
fn marks_name(func: &Func<'_>) -> bool {
    let steps = func.steps();
    let loaded = steps.iter().position(|s| {
        matches!(
            s.op,
            Op::Load {
                offset: 0xfc,
                size: 1,
                ..
            }
        )
    });
    loaded.is_some_and(|at| {
        steps[at..].iter().take(4).any(|s| {
            matches!(
                s.op,
                Op::Store {
                    offset: 0xfc,
                    size: 1,
                    ..
                }
            )
        })
    })
}

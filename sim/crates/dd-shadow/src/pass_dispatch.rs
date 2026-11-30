//! Original6febf0 dispatch conditions only. No MoveSkill/display callback runs.
//! The real point recomputes its gate from UI inputs; a native cached flag or
//! observed callback result never enters Input.
use crate::{battle_state::ActorKey, ui_qualification};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Context {
    pub root: u64,
    pub selected: u64,
    pub display: u64,
    pub selected_index: u32,
    pub formation_mask: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dispatch {
    pub moves: u32,
    pub resets: u32,
    pub battle_argument: u64,
    pub actor_argument: u64,
    pub reset_argument: u64,
    pub destination: i32,
    pub reset_flag: u8,
    pub selected_after: u32,
}

/// Raw nonzero gate semantics belong to the original callback. Tests supply
/// controlled bytes; the imported-state path supplies only a recomputed gate.
pub fn evaluate(gate: u8, input: Context) -> Dispatch {
    if gate != 0 && input.selected_index == u32::MAX {
        Dispatch {
            moves: 1,
            resets: 0,
            battle_argument: input.root.wrapping_add(0x4898),
            actor_argument: input.selected,
            reset_argument: 0,
            destination: if input.formation_mask == 0 {
                -1
            } else {
                input.formation_mask.trailing_zeros() as i32
            },
            reset_flag: 0,
            selected_after: input.selected_index,
        }
    } else {
        Dispatch {
            moves: 0,
            resets: 1,
            battle_argument: 0,
            actor_argument: 0,
            reset_argument: input.display.wrapping_add(0x17d0),
            destination: 0,
            reset_flag: 1,
            selected_after: u32::MAX,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Input {
    context: Context,
    performer: ActorKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Qualification {
    pub allowed: bool,
    pub performer: ActorKey,
    pub destination: Option<i32>,
    pub selection_after: u32,
    pub dispatch_certified: bool,
    pub execution_certified: bool,
}

impl Input {
    pub(crate) fn new(context: Context, performer: ActorKey) -> Self {
        Self { context, performer }
    }
    pub fn dispatch(&self, ui: &ui_qualification::Input) -> Result<Dispatch, String> {
        if self.context.root != ui.root()
            || self.context.selected != ui.selected()
            || self.context.display != ui.display()
            || self.context.selected_index != ui.selected_index()
        {
            return Err("无法预测: pass dispatch/UI origin differs".into());
        }
        Ok(evaluate(
            u8::from(ui.evaluate()?.pass_button_gate),
            self.context,
        ))
    }
    pub fn qualify(&self, ui: &ui_qualification::Input) -> Result<Qualification, String> {
        let dispatch = self.dispatch(ui)?;
        Ok(Qualification {
            allowed: dispatch.moves != 0,
            performer: self.performer,
            destination: (dispatch.moves != 0).then_some(dispatch.destination),
            selection_after: dispatch.selected_after,
            dispatch_certified: true,
            execution_certified: false,
        })
    }
}

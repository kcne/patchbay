//! What the rail and the ask queue layer share: the answers in flight and
//! the ask card they both draw.

use std::collections::HashMap;

use pb_proto::{AnswerAction, AskAnswer, AskId, AskView};

use crate::rail::Form;
use crate::store::{Refusal, Store};

/// Answers in flight and the notes being typed, for every surface that shows
/// asks. One of these is shared, so an answer sent from one surface leaves
/// the queue of the other at once and never reads there as "answered elsewhere".
#[derive(Default)]
pub(crate) struct Answering {
    /// The note typed for each ask.
    drafts: HashMap<AskId, String>,
    /// Answers sent that the daemon has not confirmed or refused, with their
    /// ask; the asks are out of every queue until then.
    sent: HashMap<AskId, (AskView, AskAnswer)>,
    /// The daemon's refusals, kept with their ask while it is open.
    refused: HashMap<AskId, Refusal>,
    /// Refused asks that had closed by the time the refusal came, waiting
    /// for a surface to say so.
    lost: Vec<AskView>,
    /// The ask each surface is on, whose draft stays even if the ask closes.
    held: HashMap<&'static str, AskId>,
    /// How many refusals have come back, and the last one: the ask, and the
    /// form its card goes to.
    returns: u64,
    back: Option<(AskId, Option<Form>)>,
}

impl Answering {
    /// Takes what the daemon confirmed and refused from `store`; `open` is
    /// every ask the store lists.
    pub(crate) fn intake(&mut self, store: &mut Store, open: &[AskId]) {
        for ask in store.take_confirmed() {
            self.sent.remove(&ask);
        }
        for (ask, refusal) in store.take_refusals() {
            if let Some((view, sent)) = self.sent.remove(&ask) {
                // Closed before the refusal came (answered elsewhere): the
                // person still hears their answer did not take.
                if !open.contains(&ask) {
                    self.lost.push(view);
                    continue;
                }
                let close = match (refusal.unfinished, sent.action) {
                    (
                        true,
                        Some(AnswerAction::Close {
                            resolution,
                            cleanup,
                        }),
                    ) => Some(Form::DeleteAnyway(resolution, cleanup)),
                    _ => None,
                };
                self.returns += 1;
                self.back = Some((ask, close));
            }
            self.refused.insert(ask, refusal);
        }
        // A sent answer stays until the daemon takes or refuses it, even when
        // its ask closes first: a refusal may still follow.
        self.refused.retain(|id, _| open.contains(id));
        let held: Vec<AskId> = self.held.values().copied().collect();
        self.drafts
            .retain(|id, _| open.contains(id) || held.contains(id));
    }

    /// The refusal that came back since `seen` refusals, and the count now.
    pub(crate) fn returned_since(&self, seen: u64) -> (u64, Option<(AskId, Option<Form>)>) {
        let back = (self.returns != seen).then(|| self.back.clone()).flatten();
        (self.returns, back)
    }

    /// The surface `who` is on `ask`: its draft stays while it is.
    pub(crate) fn hold(&mut self, who: &'static str, ask: Option<AskId>) {
        match ask {
            Some(ask) => self.held.insert(who, ask),
            None => self.held.remove(who),
        };
    }

    /// An answer goes out: the ask leaves every queue until the daemon takes it.
    pub(crate) fn send(&mut self, ask: &AskView, answer: &AskAnswer) {
        self.sent.insert(ask.id, (ask.clone(), answer.clone()));
        self.refused.remove(&ask.id);
    }

    pub(crate) fn is_sent(&self, ask: AskId) -> bool {
        self.sent.contains_key(&ask)
    }

    /// The next refused ask that closed meanwhile.
    pub(crate) fn pop_lost(&mut self) -> Option<AskView> {
        self.lost.pop()
    }

    pub(crate) fn has_lost(&self) -> bool {
        !self.lost.is_empty()
    }

    pub(crate) fn refusal(&self, ask: AskId) -> Option<&Refusal> {
        self.refused.get(&ask)
    }

    pub(crate) fn draft(&self, ask: AskId) -> String {
        self.drafts.get(&ask).cloned().unwrap_or_default()
    }

    pub(crate) fn draft_mut(&mut self, ask: AskId) -> &mut String {
        self.drafts.entry(ask).or_default()
    }
}

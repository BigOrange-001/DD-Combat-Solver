use super::{Arc, Leg};

/// Search forks share their entire prefix. Only publication and playback need
/// the chronological list, so appending never walks the previous decisions.
#[derive(Clone, Default)]
pub(super) struct History {
    first: Option<Arc<Leg>>,
    tail: Option<Arc<Link>>,
}

struct Link {
    prior: Option<Arc<Link>>,
    leg: Arc<Leg>,
    len: usize,
    supplies: usize,
    has_pass: bool,
}

impl History {
    pub fn first(&self) -> Option<&Arc<Leg>> { self.first.as_ref() }
    pub fn last(&self) -> Option<&Arc<Leg>> { self.tail.as_ref().map(|link| &link.leg) }
    pub fn len(&self) -> usize { self.tail.as_ref().map_or(0, |link| link.len) }
    pub fn is_empty(&self) -> bool { self.tail.is_none() }
    pub fn supply_count(&self) -> usize { self.tail.as_ref().map_or(0, |link| link.supplies) }
    pub fn has_pass(&self) -> bool { self.tail.as_ref().is_some_and(|link| link.has_pass) }

    pub fn push(&mut self, leg: Arc<Leg>) {
        if self.first.is_none() { self.first = Some(Arc::clone(&leg)); }
        self.tail = Some(Arc::new(Link {
            len: self.len() + 1,
            supplies: self.supply_count() + leg.supplies.len(),
            has_pass: self.has_pass() || leg.optional_pass,
            prior: self.tail.take(),
            leg,
        }));
    }

    pub fn ordered(&self) -> Vec<&Arc<Leg>> {
        let mut legs = Vec::with_capacity(self.len());
        let mut last = self.tail.as_deref();
        while let Some(link) = last {
            legs.push(&link.leg);
            last = link.prior.as_deref();
        }
        legs.reverse();
        legs
    }

    /// Deepest first. Link identity includes the entire preceding history.
    pub fn replay_forks(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        std::iter::successors(self.tail.as_ref(), |link| link.prior.as_ref())
            .filter(|link| Arc::strong_count(link) > 1)
            .map(|link| (link.len, Arc::as_ptr(link) as usize))
    }

    pub fn prefix(&self, len: usize) -> Self {
        let mut path = self.clone();
        while path.len() > len {
            path.tail = path.tail.as_ref().and_then(|link| link.prior.clone());
        }
        if len == 0 { path.first = None; }
        path
    }

    pub fn replace_first(&mut self, new: Option<Arc<Leg>>) {
        let mut path = Self::default();
        if let Some(leg) = new { path.push(leg); }
        for leg in self.ordered().into_iter().skip(1) { path.push(Arc::clone(leg)); }
        *self = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battle_state::{ActorKey, Side};
    use crate::route_search::{Choice, supplies::Supply};

    fn leg(round: u32, supplies: &[Supply], optional_pass: bool) -> Arc<Leg> {
        let actor = ActorKey { side: Side::Heroes, guid: 1 };
        Arc::new(Leg {
            choice: if optional_pass { Choice::Pass } else { Choice::Move(actor) },
            actor, round, cursor: 0, supplies: supplies.into(), monster_targets: Box::default(),
            details: Default::default(), move_destination: None, optional_pass,
            safe_loot_start: false, terminal: None, harm: (0, 0, 0, 0, 0),
        })
    }

    #[test]
    fn branching_and_consuming_items_preserve_each_remaining_prefix() {
        let first = leg(1, &[Supply::Bandage, Supply::HolyWater], true);
        let last = leg(2, &[Supply::Antivenom], false);
        let mut root = History::default();
        root.push(Arc::clone(&first));
        let mut branch = root.clone();
        branch.push(Arc::clone(&last));

        assert!(Arc::ptr_eq(branch.prefix(1).last().unwrap(), &first));
        assert!(branch.prefix(0).is_empty());
        assert_eq!(branch.supply_count(), 3);
        assert_eq!(root.len(), 1);
        assert_eq!(root.supply_count(), 2);

        let mut consumed = (*first).clone();
        consumed.supplies = consumed.supplies[1..].into();
        branch.replace_first(Some(Arc::new(consumed)));
        assert_eq!(branch.supply_count(), 2);
        assert!(branch.has_pass());
        let rounds: Vec<_> = branch.ordered().into_iter().map(|item| item.round).collect();
        assert_eq!(rounds, [1, 2]);

        branch.replace_first(None);
        assert!(Arc::ptr_eq(branch.first().unwrap(), &last));
        assert_eq!(branch.supply_count(), 1);
        assert!(!branch.has_pass());
        assert!(Arc::ptr_eq(root.first().unwrap(), &first));
    }
}

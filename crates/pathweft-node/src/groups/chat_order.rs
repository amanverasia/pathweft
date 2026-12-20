//! The order in which a group chat shows its messages (E-72, owner decision D-66): the order of
//! writing, as far as the signed items tell it, without clocks (docs/group-messages-spec.md §4
//! "Ordering, duplicates, and equivocation"; groups.md decision 5).
//!
//! Two relations between held items are known:
//!
//! * **Seen.** An item names in its signed `seen` the fingerprints of items its author already
//!   had. A fingerprint is part of a hash of the named item, so that item existed first. This is a
//!   fact.
//! * **Number.** An author numbers their items (`seq`) in the order they wrote them. This is the
//!   author's word: an honest author never goes back, but a member can sign any number.
//!
//! Both are followed through every held item: also retracts, retracts still waiting for their
//! target, text-free stubs and the items of blocked authors, which the chat does not show but
//! which still link what it shows. An item the store does not hold links nothing.
//!
//! Items that neither relation orders were written without knowing of each other. For them: of
//! the items that may go next (everything they had seen and their author's lower numbers already
//! placed), the one that arrived first goes first, where an item counts as arriving when the first
//! item that had seen it (directly or through others) arrived, and an author's item also when
//! their next higher number counts as arriving. So:
//!
//! * when everything arrives in the order it was written, the chat is in arrival order;
//! * a message fetched later (catch-up) goes just above the first message that had seen it; a
//!   message that it had seen and that was shown already can move up with it;
//! * a new item that no held item had seen goes to the bottom, and nothing else moves.
//!
//! A number is the author's word, so it is kept away from everyone else's messages: the arrival
//! that a number passes on goes only to the author's own lower numbers, never to what they had
//! seen. A number also counts only where it does not contradict what was seen: the numbers inside
//! a loop of the two relations together are left out. So a member's numbers can move only that
//! member's own items and the items that stand below one of them anyway (that had seen one, or come
//! later in their own author's numbers); every other item keeps its place relative to the others
//! (docs/group-messages-spec.md, "What the chat shows"). The same held items with the same arrival
//! numbers always give the same order, and the work is linear in the items and their links.
use pathweft_core::NodeId;
use pathweft_core::group::MessageFingerprint;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};

/// One held item as the order sees it.
pub(super) struct Item<'a> {
    pub(super) author: NodeId,
    pub(super) seq: u64,
    pub(super) fingerprint: MessageFingerprint,
    pub(super) seen: &'a [MessageFingerprint],
    /// The store's arrival number: unique, and rising with each item taken in.
    pub(super) arrival: u64,
}

/// The indices of `items` in chat order, the top of the chat first.
pub(super) fn order(items: &[Item]) -> Vec<usize> {
    let mut seen = Graph::new(items.len());
    let mut named: HashMap<MessageFingerprint, Vec<usize>> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        named.entry(item.fingerprint).or_default().push(index);
    }
    for (index, item) in items.iter().enumerate() {
        for fingerprint in item.seen {
            for &before in named.get(fingerprint).into_iter().flatten() {
                seen.add(before, index);
            }
        }
    }
    // When each item counts as arriving: from what was seen alone, so that no number moves an
    // item that is not its author's.
    let mut first = seen.first_arrivals(items);
    let numbers = number_edges(items);
    // Then down each author's own numbers, the highest first (`numbers` lists them rising).
    for &(from, to) in numbers.iter().rev() {
        step();
        first[from] = first[from].min(first[to]);
    }
    // A number inside a loop with what was seen contradicts it: a member signed a number lower
    // than an item they had already seen. All numbers of such a loop are left out at once, so the
    // choice does not depend on which number is looked at first.
    let mut both = seen.clone();
    for &(from, to) in &numbers {
        both.add(from, to);
    }
    let component = both.components();
    let mut graph = seen;
    for (from, to) in numbers {
        if component[from] != component[to] {
            graph.add(from, to);
        }
    }
    graph.place(items, &first)
}

// Counts the steps of an order in tests, so a test can bound the work.
#[cfg(test)]
thread_local! {
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn step() {
    #[cfg(test)]
    STEPS.with(|steps| steps.set(steps.get() + 1));
}

/// One author's items by number: every item of one number before every item of the next number
/// the author used. Two items with one number (a fork, `author_fork`) are not ordered by it. The
/// edges come per author, lowest numbers first.
fn number_edges(items: &[Item]) -> Vec<(usize, usize)> {
    let mut by_author: BTreeMap<NodeId, Vec<usize>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        by_author.entry(item.author).or_default().push(index);
    }
    let mut edges = Vec::new();
    for indices in by_author.values_mut() {
        indices.sort_by_key(|&index| (items[index].seq, items[index].arrival));
        let levels: Vec<&[usize]> = indices
            .chunk_by(|&left, &right| items[left].seq == items[right].seq)
            .collect();
        for pair in levels.windows(2) {
            for &from in pair[0] {
                for &to in pair[1] {
                    edges.push((from, to));
                }
            }
        }
    }
    edges
}

/// `after[from]` holds every `to` with an edge `from -> to`: `from` goes above `to`.
#[derive(Clone)]
struct Graph {
    after: Vec<Vec<usize>>,
}

impl Graph {
    fn new(len: usize) -> Self {
        Self {
            after: vec![Vec::new(); len],
        }
    }

    fn len(&self) -> usize {
        self.after.len()
    }

    fn add(&mut self, from: usize, to: usize) {
        if from != to && !self.after[from].contains(&to) {
            self.after[from].push(to);
        }
    }

    fn indegrees(&self) -> Vec<usize> {
        let mut counts = vec![0; self.len()];
        for edges in &self.after {
            for &to in edges {
                counts[to] += 1;
            }
        }
        counts
    }

    /// The strongly connected component of each item (Tarjan, without recursion): two items
    /// share one exactly when each reaches the other. The numbers come bottom first: every edge
    /// between two components goes to a lower number.
    fn components(&self) -> Vec<usize> {
        const NONE: usize = usize::MAX;
        let len = self.len();
        let mut index = vec![NONE; len];
        let mut low = vec![0; len];
        let mut on_stack = vec![false; len];
        let mut stack = Vec::new();
        let mut component = vec![NONE; len];
        let mut next_index = 0;
        let mut next_component = 0;
        // Each open item with the position of the next edge to follow.
        let mut calls: Vec<(usize, usize)> = Vec::new();
        for root in 0..len {
            if index[root] != NONE {
                continue;
            }
            index[root] = next_index;
            low[root] = next_index;
            next_index += 1;
            stack.push(root);
            on_stack[root] = true;
            calls.push((root, 0));
            while let Some(top) = calls.last_mut() {
                step();
                let at = top.0;
                if let Some(&to) = self.after[at].get(top.1) {
                    top.1 += 1;
                    if index[to] == NONE {
                        index[to] = next_index;
                        low[to] = next_index;
                        next_index += 1;
                        stack.push(to);
                        on_stack[to] = true;
                        calls.push((to, 0));
                    } else if on_stack[to] {
                        low[at] = low[at].min(index[to]);
                    }
                    continue;
                }
                calls.pop();
                if let Some(&(parent, _)) = calls.last() {
                    low[parent] = low[parent].min(low[at]);
                }
                if low[at] == index[at] {
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        component[member] = next_component;
                        if member == at {
                            break;
                        }
                    }
                    next_component += 1;
                }
            }
        }
        component
    }

    /// For each item the earliest arrival among the item and every item below it by an edge.
    /// Items in one loop (only possible when two held items share a fingerprint) share it.
    fn first_arrivals(&self, items: &[Item]) -> Vec<u64> {
        let component = self.components();
        let count = component.iter().map(|&at| at + 1).max().unwrap_or(0);
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); count];
        let mut first = vec![u64::MAX; count];
        for (at, &part) in component.iter().enumerate() {
            members[part].push(at);
            first[part] = first[part].min(items[at].arrival);
        }
        // Bottom first, so every component below this one is final.
        for part in 0..count {
            for &at in &members[part] {
                for &to in &self.after[at] {
                    step();
                    first[part] = first[part].min(first[component[to]]);
                }
            }
        }
        component.into_iter().map(|part| first[part]).collect()
    }

    /// Of the items that may go next, the one with the smallest (first arrival, arrival). If a loop
    /// leaves nothing ready, take the smallest unplaced item, possibly downstream of the loop.
    fn place(&self, items: &[Item], first: &[u64]) -> Vec<usize> {
        let key = |at: usize| Reverse((first[at], items[at].arrival, at));
        let mut counts = self.indegrees();
        let mut placed = vec![false; self.len()];
        let mut ready: BinaryHeap<_> = (0..self.len())
            .filter(|&at| counts[at] == 0)
            .map(key)
            .collect();
        let mut out = Vec::with_capacity(self.len());
        while out.len() < self.len() {
            step();
            let at = match ready.pop() {
                Some(Reverse((_, _, at))) => at,
                None => (0..self.len())
                    .filter(|&at| !placed[at])
                    .min_by_key(|&at| (first[at], items[at].arrival, at))
                    .expect("an item is left while the order is not complete"),
            };
            if std::mem::replace(&mut placed[at], true) {
                continue;
            }
            out.push(at);
            for &to in &self.after[at] {
                step();
                counts[to] -= 1;
                if counts[to] == 0 && !placed[to] {
                    ready.push(key(to));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test item: `name` becomes its fingerprint, `seen` names other items, `author` is a small
    /// number.
    #[derive(Clone)]
    struct Spec {
        name: u16,
        author: u8,
        seq: u64,
        seen: Vec<u16>,
        arrival: u64,
    }

    fn fingerprint(name: u16) -> MessageFingerprint {
        let [low, high] = name.to_le_bytes();
        [
            low, high, low, high, low, high, low, high, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
    }

    fn author(number: u8) -> NodeId {
        hex::encode([number; 32]).parse().unwrap()
    }

    /// The names of `specs` in chat order.
    fn names(specs: &[Spec]) -> Vec<u16> {
        let seen: Vec<Vec<MessageFingerprint>> = specs
            .iter()
            .map(|spec| {
                let mut seen: Vec<_> = spec.seen.iter().map(|&name| fingerprint(name)).collect();
                seen.sort_unstable();
                seen
            })
            .collect();
        let items: Vec<Item> = specs
            .iter()
            .zip(&seen)
            .map(|(spec, seen)| Item {
                author: author(spec.author),
                seq: spec.seq,
                fingerprint: fingerprint(spec.name),
                seen,
                arrival: spec.arrival,
            })
            .collect();
        order(&items).into_iter().map(|at| specs[at].name).collect()
    }

    /// `(name, author, seq, seen, arrival)`.
    fn specs(rows: &[(u16, u8, u64, &[u16], u64)]) -> Vec<Spec> {
        rows.iter()
            .map(|&(name, author, seq, seen, arrival)| Spec {
                name,
                author,
                seq,
                seen: seen.to_vec(),
                arrival,
            })
            .collect()
    }

    #[test]
    fn in_order_arrivals_keep_arrival_order() {
        // A conversation of three people, every reply arriving after what it answers.
        let chat = specs(&[
            (1, 1, 1, &[], 1),
            (2, 2, 1, &[1], 2),
            (3, 3, 1, &[2], 3),
            (4, 1, 2, &[3], 4),
            (5, 2, 2, &[3], 5),
            (6, 3, 2, &[4, 5], 6),
        ]);
        assert_eq!(names(&chat), vec![1, 2, 3, 4, 5, 6]);
        // Concurrent items that arrived in some order keep it.
        let concurrent = specs(&[(1, 1, 1, &[], 3), (2, 2, 1, &[], 1), (3, 3, 1, &[], 2)]);
        assert_eq!(names(&concurrent), vec![2, 3, 1]);
    }

    #[test]
    fn a_message_fetched_later_stands_just_above_the_first_message_that_had_seen_it() {
        // Shown before the fetch: 10, 15 (cites 12, not held yet), 18, 16 (cites 15 and 18).
        let before = specs(&[
            (10, 1, 1, &[], 1),
            (15, 1, 3, &[12], 2),
            (18, 4, 1, &[10], 3),
            (16, 2, 2, &[15, 18], 4),
        ]);
        assert_eq!(names(&before), vec![10, 15, 18, 16]);
        // Catch-up brings 11 and 12 (12 answers 11): they go right above 15, nothing else moves.
        let mut after = before;
        after.push(Spec {
            name: 11,
            author: 2,
            seq: 1,
            seen: vec![10],
            arrival: 5,
        });
        after.push(Spec {
            name: 12,
            author: 3,
            seq: 1,
            seen: vec![11],
            arrival: 6,
        });
        assert_eq!(names(&after), vec![10, 11, 12, 15, 18, 16]);
    }

    #[test]
    fn a_chain_fetched_in_any_order_stands_in_its_order() {
        // 9 arrived live and cites 3; 1 <- 2 <- 3 arrive later, last first.
        let chat = specs(&[
            (9, 4, 1, &[3], 1),
            (3, 1, 3, &[2], 2),
            (1, 1, 1, &[], 3),
            (2, 1, 2, &[1], 4),
        ]);
        assert_eq!(names(&chat), vec![1, 2, 3, 9]);
    }

    #[test]
    fn one_authors_items_go_by_number_even_without_a_seen_link() {
        // Author 1's number 4 arrived before their number 3, and neither names the other.
        let chat = specs(&[(4, 1, 4, &[], 1), (5, 2, 1, &[], 2), (3, 1, 3, &[], 3)]);
        assert_eq!(names(&chat), vec![3, 4, 5]);
        // A gap in the numbers changes nothing.
        let gap = specs(&[(9, 1, 9, &[], 1), (2, 1, 2, &[], 2)]);
        assert_eq!(names(&gap), vec![2, 9]);
    }

    #[test]
    fn arrival_passes_back_through_the_whole_number_chain() {
        let chat = specs(&[
            (3, 1, 3, &[], 1),
            (9, 2, 9, &[], 2),
            (1, 1, 1, &[], 3),
            (2, 1, 2, &[], 4),
        ]);
        assert_eq!(names(&chat), vec![1, 2, 3, 9]);
    }

    #[test]
    fn a_fork_stays_between_the_authors_lower_and_higher_numbers() {
        // Author 1 signed two different items with number 2 (an `author_fork`).
        let chat = specs(&[
            (3, 1, 3, &[], 1),
            (22, 1, 2, &[], 2),
            (21, 1, 2, &[], 3),
            (1, 1, 1, &[], 4),
        ]);
        assert_eq!(names(&chat), vec![1, 22, 21, 3]);
    }

    #[test]
    fn a_number_that_contradicts_what_was_seen_is_left_out() {
        // Author 1 wrote 10 with number 10, 2 answered it, then author 1 signed 30 with number 3
        // after seeing 2. The numbers say 30 before 10; what was seen says 10, 2, 30.
        let chat = specs(&[
            (30, 1, 3, &[2], 1),
            (10, 1, 10, &[], 2),
            (2, 2, 1, &[10], 3),
        ]);
        assert_eq!(names(&chat), vec![10, 2, 30]);
        // Any arrival order gives the same.
        let other = specs(&[
            (2, 2, 1, &[10], 1),
            (30, 1, 3, &[2], 2),
            (10, 1, 10, &[], 3),
        ]);
        assert_eq!(names(&other), vec![10, 2, 30]);
    }

    #[test]
    fn a_loop_of_seen_links_is_opened_and_every_item_is_placed_once() {
        // Only possible if two items shared a fingerprint; the order must still end.
        let chat = specs(&[
            (1, 1, 1, &[3], 2),
            (2, 2, 1, &[1], 3),
            (3, 3, 1, &[2], 1),
            (4, 4, 1, &[3], 4),
        ]);
        let order = names(&chat);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![1, 2, 3, 4]);
        assert_eq!(order.last(), Some(&4), "{order:?}");
        // Two items with one fingerprint both take the links of that fingerprint.
        let shared = specs(&[(7, 1, 1, &[], 1), (7, 2, 1, &[], 2), (8, 3, 1, &[7], 3)]);
        assert_eq!(names(&shared), vec![7, 7, 8]);
    }

    #[test]
    fn an_empty_store_and_a_single_item() {
        assert!(names(&[]).is_empty());
        assert_eq!(names(&specs(&[(5, 1, 1, &[5], 1)])), vec![5]);
    }

    /// A small deterministic generator, so the property test needs no crate.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    /// A random honest history: each item is written by one of four authors, numbers rise per
    /// author, and `seen` names up to four items its author could have known, among them the
    /// author's own last item when the author has one. Returns the items in writing order.
    fn history(random: &mut Random, len: usize) -> Vec<Spec> {
        loose_history(random, len, 100)
    }

    /// As [`history`], but an item names its author's own last item only in `own` percent of
    /// cases, so that some of one author's items are linked by their numbers alone.
    fn loose_history(random: &mut Random, len: usize, own: usize) -> Vec<Spec> {
        let mut out: Vec<Spec> = Vec::new();
        let mut numbers = [0_u64; 4];
        for index in 0..len {
            let author = random.below(4);
            numbers[author] += 1;
            let mut seen = Vec::new();
            if let Some(last) = out
                .iter()
                .rev()
                .find(|spec| spec.author == author as u8 + 1)
                && random.below(100) < own
            {
                seen.push(last.name);
            }
            for _ in 0..random.below(4) {
                if index > 0 {
                    let name = out[random.below(index)].name;
                    if !seen.contains(&name) {
                        seen.push(name);
                    }
                }
            }
            seen.truncate(4);
            out.push(Spec {
                name: index as u16 + 1,
                author: author as u8 + 1,
                seq: numbers[author],
                seen,
                arrival: 0,
            });
        }
        out
    }

    /// Leaves out about one item in `one_in` (not fetched yet, or pruned): the others still name
    /// it, and those names link nothing.
    fn drop_some(random: &mut Random, chat: &mut Vec<Spec>, one_in: usize) {
        chat.retain(|_| random.below(one_in) != 0);
    }

    /// Arrival numbers in a random order.
    fn arrive_shuffled(random: &mut Random, chat: &mut [Spec]) {
        let mut arrivals: Vec<u64> = (1..=chat.len() as u64).collect();
        for at in (1..arrivals.len()).rev() {
            arrivals.swap(at, random.below(at + 1));
        }
        for (spec, arrival) in chat.iter_mut().zip(arrivals) {
            spec.arrival = arrival;
        }
    }

    fn shuffled(random: &mut Random, chat: &[Spec]) -> Vec<Spec> {
        let mut out = chat.to_vec();
        for at in (1..out.len()).rev() {
            out.swap(at, random.below(at + 1));
        }
        out
    }

    /// Every item once, and never above an item it names in `seen`.
    fn assert_placed_once_below_what_was_seen(chat: &[Spec], order: &[u16], round: usize) {
        let mut sorted = order.to_vec();
        sorted.sort_unstable();
        let mut expected: Vec<u16> = chat.iter().map(|spec| spec.name).collect();
        expected.sort_unstable();
        assert_eq!(sorted, expected, "round {round}: every item once");
        let place = |name: u16| order.iter().position(|&at| at == name);
        for spec in chat {
            for &before in &spec.seen {
                if let Some(before) = place(before) {
                    assert!(before < place(spec.name).unwrap(), "round {round}: seen");
                }
            }
        }
    }

    #[test]
    fn random_histories_keep_every_relation_and_arrival_order_where_it_is_free() {
        let mut random = Random(0x5eed_1234_abcd_0001);
        for round in 0..600 {
            let len = 1 + random.below(40);
            // A third of the rounds as an honest app writes them; the others also with items
            // that name their author's last item seldom or never, and with items not held.
            let own = [100, 50, 0][round % 3];
            let mut chat = loose_history(&mut random, len, own);
            if round % 3 != 0 {
                drop_some(&mut random, &mut chat, 4);
            }
            arrive_shuffled(&mut random, &mut chat);
            let order = names(&chat);
            assert_placed_once_below_what_was_seen(&chat, &order, round);
            let place = |name: u16| order.iter().position(|&at| at == name).unwrap();
            for spec in &chat {
                for other in &chat {
                    if other.author == spec.author && other.seq < spec.seq {
                        assert!(place(other.name) < place(spec.name), "round {round}: seq");
                    }
                }
            }
            // The same items in another index order give the same chat.
            let other = shuffled(&mut random, &chat);
            assert_eq!(names(&other), order, "round {round}: index order");
            // Arriving in writing order gives arrival order.
            for (index, spec) in chat.iter_mut().enumerate() {
                spec.arrival = index as u64 + 1;
            }
            let written: Vec<u16> = chat.iter().map(|spec| spec.name).collect();
            assert_eq!(names(&chat), written, "round {round}: in order");
        }
    }

    /// The items that no item of `liar` reaches by `seen` or by another author's numbers, and
    /// that are not the liar's: the ones whose places the liar's numbers must not change.
    fn out_of_reach(chat: &[Spec], liar: u8) -> Vec<u16> {
        let mut reached: Vec<u16> = chat
            .iter()
            .filter(|spec| spec.author == liar)
            .map(|spec| spec.name)
            .collect();
        loop {
            let more: Vec<u16> = chat
                .iter()
                .filter(|spec| !reached.contains(&spec.name))
                .filter(|spec| {
                    spec.seen.iter().any(|name| reached.contains(name))
                        || chat.iter().any(|lower| {
                            lower.author == spec.author
                                && lower.seq < spec.seq
                                && reached.contains(&lower.name)
                        })
                })
                .map(|spec| spec.name)
                .collect();
            if more.is_empty() {
                break;
            }
            reached.extend(more);
        }
        chat.iter()
            .map(|spec| spec.name)
            .filter(|name| !reached.contains(name))
            .collect()
    }

    #[test]
    fn random_lies_about_numbers_move_only_the_liars_items_and_what_stands_below_them() {
        let mut random = Random(0x0bad_5eed_4242_0005);
        for round in 0..600 {
            let len = 2 + random.below(40);
            let mut chat = loose_history(&mut random, len, [100, 50, 0][round % 3]);
            drop_some(&mut random, &mut chat, 5);
            arrive_shuffled(&mut random, &mut chat);
            // Author 1 signs any numbers, also numbers lower than items they had seen and
            // numbers used twice; another set of lies must not move anyone else.
            let lie = |chat: &mut [Spec], random: &mut Random| {
                for spec in chat.iter_mut().filter(|spec| spec.author == 1) {
                    spec.seq = 1 + random.below(len) as u64;
                }
            };
            lie(&mut chat, &mut random);
            let order = names(&chat);
            assert_placed_once_below_what_was_seen(&chat, &order, round);
            assert_eq!(
                names(&shuffled(&mut random, &chat)),
                order,
                "round {round}: index order"
            );
            let others = out_of_reach(&chat, 1);
            let kept = |order: &[u16]| -> Vec<u16> {
                order
                    .iter()
                    .copied()
                    .filter(|name| others.contains(name))
                    .collect()
            };
            let mut again = chat.clone();
            lie(&mut again, &mut random);
            let other_order = names(&again);
            assert_placed_once_below_what_was_seen(&again, &other_order, round);
            assert_eq!(
                kept(&other_order),
                kept(&order),
                "round {round}: others moved"
            );
            // Honest numbers for the liar too: still the same order for everyone else.
            let mut by_writing = again.clone();
            by_writing.sort_by_key(|spec| spec.name);
            let mut count = 0;
            for spec in by_writing.iter_mut().filter(|spec| spec.author == 1) {
                count += 1;
                spec.seq = count;
            }
            let honest = names(&by_writing);
            assert_eq!(kept(&honest), kept(&order), "round {round}: honest liar");
            // Others' own numbers still hold among the items the liar does not reach.
            let place = |name: u16| order.iter().position(|&at| at == name).unwrap();
            for spec in chat.iter().filter(|spec| others.contains(&spec.name)) {
                for lower in chat.iter().filter(|lower| others.contains(&lower.name)) {
                    if lower.author == spec.author && lower.seq < spec.seq {
                        assert!(place(lower.name) < place(spec.name), "round {round}: seq");
                    }
                }
            }
        }
    }

    #[test]
    fn a_lower_number_that_names_another_members_message_moves_no_one_else() {
        // The review's attack (E-72 review M1). Member 9 plants item 200 with number 1000, which
        // nobody else has seen. Then members 1 and 2 write two branches without knowing of each
        // other (1 writes 1..=20, 2 writes 21..=40), and they arrive interleaved.
        let mut chat = vec![Spec {
            name: 200,
            author: 9,
            seq: 1000,
            seen: vec![],
            arrival: 10,
        }];
        for turn in 0..20_u16 {
            for (author, base) in [(1_u8, 1_u16), (2, 21)] {
                let name = base + turn;
                chat.push(Spec {
                    name,
                    author,
                    seq: u64::from(turn) + 1,
                    seen: if turn == 0 { vec![] } else { vec![name - 1] },
                    arrival: 11 + 2 * u64::from(turn) + u64::from(author - 1),
                });
            }
        }
        let before = names(&chat);
        let others = |order: &[u16]| -> Vec<u16> {
            order.iter().copied().filter(|&name| name < 200).collect()
        };
        assert_eq!(others(&before)[..4], [1, 21, 2, 22]);
        // Then member 9 signs 201 with number 7, naming the last of member 1's branch. The
        // number puts 201 above 200; it must not pull member 1's branch above member 2's. 201
        // stands just below what it named, and 200 now just below 201.
        chat.push(Spec {
            name: 201,
            author: 9,
            seq: 7,
            seen: vec![20],
            arrival: 51,
        });
        let after = names(&chat);
        assert_eq!(others(&after), others(&before));
        let place = |name: u16| after.iter().position(|&at| at == name).unwrap();
        assert_eq!((place(201), place(200)), (place(20) + 1, place(20) + 2));
    }

    #[test]
    fn one_contradicting_number_in_a_full_store_costs_linear_work() {
        // About the store's most (256 messages and 256 stubs): 511 honest items and one item of
        // author 1 with a number below all of theirs that names their newest items.
        let mut random = Random(0x0f00_d5ee_d000_0006);
        let mut chat = history(&mut random, 511);
        let newest: Vec<u16> = chat
            .iter()
            .rev()
            .filter(|spec| spec.author == 1)
            .take(4)
            .map(|spec| spec.name)
            .collect();
        chat.push(Spec {
            name: 512,
            author: 1,
            seq: 0,
            seen: newest,
            arrival: 0,
        });
        arrive_shuffled(&mut random, &mut chat);
        let links: usize = chat.iter().map(|spec| spec.seen.len()).sum::<usize>() + chat.len();
        STEPS.with(|steps| steps.set(0));
        let started = std::time::Instant::now();
        let order = names(&chat);
        let took = started.elapsed();
        let steps = STEPS.with(std::cell::Cell::get);
        eprintln!(
            "512 items, {links} links, one contradicting number: {steps} steps, {took:?} \
             (test build)"
        );
        assert_placed_once_below_what_was_seen(&chat, &order, 0);
        // Each pass looks at every item and link a fixed number of times.
        assert!(
            steps <= 8 * (chat.len() + links),
            "{steps} steps for {} items and {links} links",
            chat.len()
        );
    }

    #[test]
    fn a_new_item_that_nothing_had_seen_goes_to_the_bottom_and_nothing_moves() {
        let mut random = Random(0x0dd5_eed5_7777_0003);
        for round in 0..200 {
            let len = 2 + random.below(30);
            let mut chat = history(&mut random, len);
            let mut arrivals: Vec<u64> = (1..=len as u64).collect();
            for at in (1..len).rev() {
                arrivals.swap(at, random.below(at + 1));
            }
            for (spec, arrival) in chat.iter_mut().zip(&arrivals) {
                spec.arrival = *arrival;
            }
            // The newest written item that no other item names, as if it arrived last.
            let Some(tip) = (0..len)
                .rev()
                .find(|&at| chat.iter().all(|spec| !spec.seen.contains(&chat[at].name)))
            else {
                continue;
            };
            let tip = chat.remove(tip);
            if chat
                .iter()
                .any(|spec| spec.author == tip.author && spec.seq > tip.seq)
            {
                continue;
            }
            let before = names(&chat);
            let name = tip.name;
            chat.push(Spec {
                arrival: len as u64 + 1,
                ..tip
            });
            let mut expected = before;
            expected.push(name);
            assert_eq!(names(&chat), expected, "round {round}");
        }
    }
}

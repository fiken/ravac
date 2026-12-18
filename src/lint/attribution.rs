use super::SourceWarnings;
use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
use crate::syntax::Class;
use std::ops::Range;

#[derive(Default)]
pub(crate) struct Order(Vec<Vec<Segment>>);

struct Segment {
    range: Range<usize>,
    at: (usize, usize),
    sequence: usize,
}

impl Order {
    pub(crate) fn new(sources: &[SourceWarnings], classes: &Classes<'_>) -> Self {
        let mut nodes = vec![];
        let mut indices = HashMap::default();
        let mut roots = vec![];
        for (file, source) in sources.iter().enumerate() {
            for (name, span) in &source.top_levels {
                let Some(top) = classes.source_class(name) else {
                    continue;
                };
                if top.hierarchy_sites.is_none() {
                    continue;
                }
                roots.push(nodes.len());
                for class in std::iter::once(top)
                    .chain(top.nested.iter().filter_map(|n| classes.source_class(n)))
                {
                    let Some(sites) = &class.hierarchy_sites else {
                        continue;
                    };
                    indices.insert(class.name.as_str(), nodes.len());
                    let start = if class.enclosing.is_none() {
                        span.start
                    } else if class.anonymous.is_some() {
                        sites.declaration
                    } else {
                        sites.start
                    };
                    nodes.push(Node {
                        class,
                        file,
                        span: start..sites.end.saturating_add(1),
                        children: vec![],
                    });
                }
            }
        }
        let mut reordered = false;
        for i in 0..nodes.len() {
            let node = &nodes[i];
            if let Some(&parent) = node.class.parent.as_deref().and_then(|n| indices.get(n)) {
                let parent = &nodes[parent];
                reordered |= (parent.file, parent.span.start) > (node.file, node.span.start);
            }
            if let Some(&owner) = node.class.enclosing.as_deref().and_then(|n| indices.get(n)) {
                nodes[owner].children.push(i);
            }
        }
        if !reordered {
            return Self::default();
        }
        let starts: Vec<_> = nodes.iter().map(|n| n.span.start).collect();
        for node in &mut nodes {
            node.children.sort_unstable_by_key(|i| starts[*i]);
        }
        let mut walk = Walk {
            nodes: &nodes,
            indices,
            state: vec![0; nodes.len()],
            ranges: (0..sources.len()).map(|_| vec![]).collect(),
            next: 0,
        };
        for root in roots {
            walk.class(root, None);
        }
        for ranges in &mut walk.ranges {
            ranges.sort_unstable_by_key(|s| s.range.start);
        }
        Self(walk.ranges)
    }

    pub(super) fn key(&self, file: usize, pos: usize, flow: bool) -> (usize, usize, usize) {
        if !flow
            && let Some(ranges) = self.0.get(file)
            && let Some(i) = ranges
                .partition_point(|s| s.range.start <= pos)
                .checked_sub(1)
            && let s = &ranges[i]
            && s.range.contains(&pos)
        {
            return (s.at.0, s.at.1, s.sequence);
        }
        (file, pos, usize::MAX)
    }

    pub(crate) fn order_body_errors(
        &self,
        diagnostics: &mut Vec<super::Located>,
        start: usize,
        flow_ends: &HashSet<(usize, usize)>,
        stop: crate::phases::StopPolicy,
    ) {
        if self.0.is_empty() {
            return;
        }
        let mut early = Vec::new();
        for (file, pos, mut message) in diagnostics.extract_if(start.., |(file, pos, _)| {
            !flow_ends.contains(&(*file, *pos)) && self.key(*file, *pos, false).2 != usize::MAX
        }) {
            let (file, anchor, sequence) = self.key(file, pos, false);
            message.attribution_order = Some((sequence, pos));
            early.push((file, anchor, message));
        }
        if early.is_empty() {
            return;
        }
        early.sort_by_key(|(file, pos, message)| (*file, *pos, message.attribution_key().0));
        let mut early = early.into_iter().peekable();
        let mut attributed_error = false;
        for entry in diagnostics.split_off(start) {
            while let Some(lifted) = early.next_if(|e| (e.0, e.1) <= (entry.0, entry.1)) {
                diagnostics.push(lifted);
                attributed_error = true;
            }
            if attributed_error
                && flow_ends.contains(&(entry.0, entry.1))
                && !stop.allows(crate::phases::Phase::Flow, true)
            {
                continue;
            }
            diagnostics.push(entry);
        }
        diagnostics.extend(early);
    }
}

pub(crate) fn retain_first_source_features(
    diagnostics: &mut Vec<super::Located>,
    sources: &[SourceWarnings],
    classes: &Classes<'_>,
) {
    let mut sites = diagnostics
        .iter()
        .filter_map(|(file, pos, message)| {
            message
                .source_feature
                .map(|feature| ((*file, feature), *pos))
        })
        .peekable();
    if sites.peek().is_none() {
        return;
    }
    let order = Order::new(sources, classes);
    let mut first = HashMap::default();
    for ((file, feature), pos) in sites {
        let key = (order.key(file, pos, false), pos);
        let entry = first.entry((file, feature)).or_insert(key);
        *entry = (*entry).min(key);
    }
    use crate::diagnostics::keys::SourceFeature;
    diagnostics.retain(|(file, pos, msg)| {
        // The parser may have already disabled pattern switches for this file at
        // a case label, before attribution sees even the first selector.
        if msg.source_feature == Some(SourceFeature::PatternSwitch)
            && first.contains_key(&(*file, SourceFeature::PatternSwitchLabel))
        {
            return false;
        }
        msg.source_feature
            .is_none_or(|f| first[&(*file, f)].1 == *pos)
    });
}

struct Node<'a> {
    class: &'a Class,
    file: usize,
    span: Range<usize>,
    children: Vec<usize>,
}

struct Walk<'a> {
    nodes: &'a [Node<'a>],
    indices: HashMap<&'a str, usize>,
    state: Vec<u8>,
    ranges: Vec<Vec<Segment>>,
    next: usize,
}

impl Walk<'_> {
    fn range(&mut self, file: usize, range: Range<usize>, cause: Option<(usize, usize)>) {
        if let Some(at) = cause
            && !range.is_empty()
        {
            self.ranges[file].push(Segment {
                range,
                at,
                sequence: self.next,
            });
            self.next += 1;
        }
    }
    fn class(&mut self, i: usize, cause: Option<(usize, usize)>) {
        let node = &self.nodes[i];
        // Attr visits the superclass and owner first. Either can trigger attribution of this class.
        if self.state[i] == 0 {
            self.state[i] = 1;
            for name in [
                node.class.parent.as_deref(),
                node.class.enclosing.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(&dep) = self.indices.get(name) {
                    self.class(dep, Some(cause.unwrap_or((node.file, node.span.start))))
                }
            }
        }
        if std::mem::replace(&mut self.state[i], 2) == 2 {
            return;
        }
        let mut start = node.span.start;
        for &child in &node.children {
            let span = &self.nodes[child].span;
            self.range(node.file, start..span.start, cause);
            self.class(child, cause);
            start = span.end;
        }
        self.range(node.file, start..node.span.end, cause);
    }
}

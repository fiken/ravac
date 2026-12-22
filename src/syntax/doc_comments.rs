use super::Parser;
use crate::lint::{Warning, WarningKind};

pub(super) struct Comment {
    pub token: usize,
    offset: usize,
}

impl Comment {
    pub fn at(offset: usize) -> Self {
        Self {
            token: usize::MAX,
            offset,
        }
    }
}

pub(super) fn line_group_end(text: &str, mut end: usize) -> usize {
    while let Some(next) = text[end..]
        .strip_prefix("\r\n")
        .or_else(|| text[end..].strip_prefix(['\r', '\n']))
    {
        let line = next.trim_start_matches([' ', '\t', '\x0c']);
        if !line.starts_with("///") {
            break;
        }
        end = text.len() - line.len() + line.find(['\r', '\n']).unwrap_or(line.len());
    }
    end
}

impl<'a> Parser<'a> {
    fn take_doc_comments(&mut self, until: usize) -> &'a [Comment] {
        let count = self.pending_docs.partition_point(|c| c.token <= until);
        let (comments, rest) = self.pending_docs.split_at(count);
        self.pending_docs = rest;
        comments
    }

    pub(super) fn discard_doc_comments(&mut self) {
        if !self.pending_docs.is_empty() {
            self.take_doc_comments(self.words[self.pos].0);
        }
    }

    /// Whether parsing the body from the current token to `end` would neither attach nor discard a
    /// comment, except those before the body.
    pub(super) fn body_without_docs(&self, end: usize) -> bool {
        let body = self.words[self.pos].0..self.words[end - 1].0;
        let next = self.pending_docs.partition_point(|c| c.token <= body.start);
        self.unattached_docs.is_empty()
            && self.pending_docs.get(next).is_none_or(|c| c.token > body.end)
    }

    pub(super) fn skip_body_docs(&mut self, end: usize) {
        if !self.pending_docs.is_empty() {
            self.take_doc_comments(self.words[end - 1].0);
        }
    }

    fn has_doc_comment(&self, token: usize) -> bool {
        self.source
            .doc_comments
            .binary_search_by_key(&token, |c| c.token)
            .is_ok()
    }

    pub(super) fn local_type_doc_comments(&mut self, start: usize, name: usize) {
        if !self.pending_docs.is_empty() && self.has_doc_comment(start) {
            self.take_doc_comments(name);
        }
    }

    pub(super) fn save_doc_comments(
        &mut self,
        start: Option<usize>,
        until: usize,
    ) -> Option<(usize, &'a [Comment])> {
        if self.pending_docs.is_empty() && self.unattached_docs.is_empty() {
            return None;
        }
        let comments = self.take_doc_comments(until);
        if let Some(primary) = start.filter(|&token| self.has_doc_comment(token)) {
            return Some((primary, comments));
        }
        // javac shares pending comments among declarations without a primary comment.
        if !comments.is_empty() {
            self.unattached_docs = comments;
        }
        None
    }

    pub(super) fn attach_doc_comments(
        &mut self,
        saved: Option<(usize, &'a [Comment])>,
        scope: usize,
    ) {
        let (mut primary, comments) = match saved {
            Some((token, comments)) => (Some(token), comments),
            None => (None, std::mem::take(&mut self.unattached_docs)),
        };
        for comment in comments {
            if Some(comment.token) == primary {
                primary = None;
            } else {
                self.warnings.events.push(Warning {
                    offset: comment.offset,
                    kind: WarningKind::DanglingDocComment(scope),
                });
            }
        }
    }
}

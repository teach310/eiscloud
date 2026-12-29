//! 様子、質問、届いた答えを置く所。画面とは別のスレッドから替えてよい。

use crate::{Status, View, view};
use eisdrive::gate::{Answer, Question};
use std::collections::BTreeSet;

pub struct Board {
    status: Status,
    questions: Vec<Question>,
    /// 答えを送った番号。次に `show` されるまで
    sent: BTreeSet<u64>,
    inbox: Vec<(u64, Answer)>,
}

impl Default for Board {
    fn default() -> Board {
        Board { status: Status::Synced, questions: Vec::new(), sent: BTreeSet::new(), inbox: Vec::new() }
    }
}

impl Board {
    pub fn set_status(&mut self, status: Status) {
        self.status = status;
    }
    pub fn show(&mut self, questions: &[&Question]) {
        self.questions = questions.iter().map(|&q| q.clone()).collect();
        self.questions.sort_by_key(|q| q.no);
        self.sent.clear();
    }
    /// 同じ番号への答えは、1回だけ受ける。もうない番号も、そのまま渡す（受けた側が、効かないものとする）
    pub fn press(&mut self, no: u64, answer: Answer) {
        if self.sent.insert(no) {
            self.inbox.push((no, answer));
        }
    }
    pub fn answers(&mut self) -> Vec<(u64, Answer)> {
        std::mem::take(&mut self.inbox)
    }
    pub fn view(&self, folder: bool) -> View {
        view(self.status, &self.questions, &self.sent, folder)
    }
}

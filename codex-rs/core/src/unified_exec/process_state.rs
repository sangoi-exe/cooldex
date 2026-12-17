//! Exit, failure, and sandbox-denial facts shared by process lifecycle observers.
//! Apply transitions under the watch channel's write lock to preserve concurrent updates.

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct ProcessState {
    pub(crate) has_exited: bool,
    pub(crate) exit_code: Option<i32>,
    pub(crate) failure_message: Option<String>,
    pub(crate) sandbox_denied: bool,
}

impl ProcessState {
    // Merge-safety anchor: a later lifecycle report without a code or with a secondary failure must not replace facts already recovered.
    pub(crate) fn exited(&mut self, exit_code: Option<i32>) {
        self.has_exited = true;
        self.exit_code = exit_code.or(self.exit_code);
    }

    pub(crate) fn failed(&mut self, message: String) {
        self.has_exited = true;
        self.failure_message.get_or_insert(message);
    }
}

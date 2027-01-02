//! A setting that is saved as a whole, where only the newest value matters.

/// One save at a time. A value chosen meanwhile goes out after it, those in between never do.
#[derive(Debug)]
pub struct NewestSave<T> {
    running: Option<Values<T>>,
}

#[derive(Debug)]
struct Values<T> {
    /// What the service has.
    saved: T,
    /// What was chosen last.
    newest: T,
}

/// Each with the value that shows now.
#[derive(Debug, PartialEq, Eq)]
pub enum AfterSave<T> {
    Done(T),
    /// This was chosen meanwhile.
    SendNewest(T),
    /// The save failed. This is what the service has.
    GoBack(T),
}

impl<T> Default for NewestSave<T> {
    fn default() -> Self {
        NewestSave { running: None }
    }
}

impl<T: Clone + PartialEq> NewestSave<T> {
    /// `before` is the value before this choice. Says whether to send it now.
    pub fn start(&mut self, before: T, wanted: T) -> bool {
        match &mut self.running {
            Some(values) => {
                values.newest = wanted;
                false
            }
            None => {
                self.running = Some(Values {
                    saved: before,
                    newest: wanted,
                });
                true
            }
        }
    }

    /// What was chosen last, while a save runs.
    pub fn newest(&self) -> Option<&T> {
        self.running.as_ref().map(|values| &values.newest)
    }

    /// For a save that failed, before `finish`: `shown` is somebody else's value if it is none of
    /// these, and then that is what the service has.
    pub fn found(&mut self, shown: T, sent: &T) {
        if let Some(values) = &mut self.running
            && shown != *sent
            && shown != values.newest
        {
            values.saved = shown;
        }
    }

    pub fn finish(&mut self, sent: T, worked: bool) -> AfterSave<T> {
        let Some(mut values) = self.running.take() else {
            return AfterSave::Done(sent);
        };
        let was_newest = sent == values.newest;
        if worked {
            values.saved = sent;
        }
        if values.saved == values.newest {
            return AfterSave::Done(values.newest);
        }
        if was_newest {
            return AfterSave::GoBack(values.saved);
        }
        let newest = values.newest.clone();
        self.running = Some(values);
        AfterSave::SendNewest(newest)
    }
}

#[cfg(test)]
mod tests {
    use super::{AfterSave, NewestSave};

    #[test]
    fn only_the_newest_value_goes_out_after_the_running_save() {
        let mut save = NewestSave::default();
        assert!(save.start(1, 2));
        assert!(!save.start(2, 3));
        assert!(!save.start(3, 4));
        assert_eq!(save.finish(2, true), AfterSave::SendNewest(4));
        assert_eq!(save.newest(), Some(&4));
        assert_eq!(save.finish(4, true), AfterSave::Done(4));
        assert_eq!(save.newest(), None);
    }

    #[test]
    fn a_failure_goes_back_to_what_was_saved_last() {
        let mut save = NewestSave::default();
        save.start(1, 2);
        save.start(2, 3);
        assert_eq!(save.finish(2, true), AfterSave::SendNewest(3));
        assert_eq!(save.finish(3, false), AfterSave::GoBack(2));
        assert!(save.start(2, 3));
        save.start(3, 4);
        assert_eq!(save.finish(3, false), AfterSave::SendNewest(4));
        assert_eq!(save.finish(4, false), AfterSave::GoBack(2));
    }

    #[test]
    fn a_failure_goes_back_to_what_somebody_else_saved() {
        let mut save = NewestSave::default();
        save.start(1, 2);
        save.start(2, 3);
        save.found(9, &2);
        assert_eq!(save.finish(2, false), AfterSave::SendNewest(3));
        save.found(3, &3);
        assert_eq!(save.finish(3, false), AfterSave::GoBack(9));
    }

    #[test]
    fn a_value_chosen_back_is_not_sent_again_after_a_failure() {
        let mut save = NewestSave::default();
        save.start(1, 2);
        save.start(2, 1);
        assert_eq!(save.finish(2, false), AfterSave::Done(1));
        assert_eq!(save.newest(), None);
    }
}

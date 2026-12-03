use std::any::Any;

pub(crate) trait AnyExt {
    /// The message of a caught panic.
    fn panic_message(&self) -> String;
}

impl AnyExt for dyn Any + Send {
    fn panic_message(&self) -> String {
        self.downcast_ref::<&str>()
            .map(std::string::ToString::to_string)
            .or_else(|| self.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string())
    }
}

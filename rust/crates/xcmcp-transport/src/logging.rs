use std::fmt::Arguments;
use std::io::{self, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};

pub(crate) fn log(message: Arguments<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let stderr = io::stderr();
        let mut output = stderr.lock();
        write_best_effort(&mut output, message);
    }));
}

fn write_best_effort(output: &mut impl Write, message: Arguments<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _ = output.write_fmt(message);
        let _ = output.write_all(b"\n");
    }));
}

#[cfg(test)]
mod tests {
    use super::write_best_effort;
    use std::io::{self, Write};

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }
    }

    struct PanickingWriter;

    impl Write for PanickingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            panic!("writer panicked")
        }

        fn flush(&mut self) -> io::Result<()> {
            panic!("writer panicked")
        }
    }

    #[test]
    fn best_effort_logging_contains_writer_errors_and_panics() {
        write_best_effort(&mut FailingWriter, format_args!("test log"));
        write_best_effort(&mut PanickingWriter, format_args!("test log"));
    }
}

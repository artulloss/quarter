//! Reference-counted activity shared by all off-thread operations.
//! Guards live on worker threads, so abandoning a receiver does not report
//! idle while its blocking operation is still running.

use quarter_platform::{EventSink, PlatformEvent};
use std::sync::{Arc, Mutex, OnceLock};

static ACTIVITY: OnceLock<Arc<Activity>> = OnceLock::new();

pub(crate) fn install(sink: EventSink) {
    let _ = ACTIVITY.set(Arc::new(Activity { pending: Mutex::new(0), sink }));
}

pub(crate) fn begin() -> Option<Operation> {
    ACTIVITY.get().map(Activity::begin)
}

struct Activity {
    pending: Mutex<usize>,
    sink: EventSink,
}

impl Activity {
    fn begin(self: &Arc<Self>) -> Operation {
        // Serialize notifications with count changes so concurrent workers
        // cannot deliver an old idle notification after a new busy one.
        let mut pending = self.pending.lock().unwrap();
        *pending += 1;
        if *pending == 1 {
            (self.sink)(PlatformEvent::BusyChanged(true));
        }
        Operation(self.clone())
    }
}

pub(crate) struct Operation(Arc<Activity>);

impl Drop for Operation {
    fn drop(&mut self) {
        let mut pending = self.0.pending.lock().unwrap();
        *pending -= 1;
        if *pending == 0 {
            (self.0.sink)(PlatformEvent::BusyChanged(false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity() -> (Arc<Activity>, Arc<Mutex<Vec<PlatformEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        (
            Arc::new(Activity {
                pending: Mutex::new(0),
                sink: Arc::new(move |event| output.lock().unwrap().push(event)),
            }),
            events,
        )
    }

    #[test]
    fn overlapping_operations_only_become_idle_after_the_last_drop() {
        let (activity, events) = activity();
        let first = activity.begin();
        let second = activity.begin();
        drop(first);
        assert_eq!(*events.lock().unwrap(), [PlatformEvent::BusyChanged(true)]);
        drop(second);
        assert_eq!(
            *events.lock().unwrap(),
            [PlatformEvent::BusyChanged(true), PlatformEvent::BusyChanged(false)]
        );
    }

    #[test]
    fn abandoning_a_receiver_keeps_activity_until_the_worker_finishes() {
        let (activity, events) = activity();
        let operation = activity.begin();
        let (send, receive) = std::sync::mpsc::channel::<()>();
        let (finish, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let _operation = operation;
            wait.recv().unwrap();
            let _ = send.send(());
        });
        drop(receive);
        assert_eq!(*events.lock().unwrap(), [PlatformEvent::BusyChanged(true)]);
        finish.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            [PlatformEvent::BusyChanged(true), PlatformEvent::BusyChanged(false),]
        );
    }

    #[test]
    fn error_and_panic_release_activity() {
        let (activity, events) = activity();
        let fail = || -> Result<(), ()> {
            let _operation = activity.begin();
            Err(())
        };
        assert!(fail().is_err());
        let worker = activity.clone();
        assert!(
            std::thread::spawn(move || {
                let _operation = worker.begin();
                panic!("failed operation");
            })
            .join()
            .is_err()
        );
        assert_eq!(*activity.pending.lock().unwrap(), 0);
        assert_eq!(
            *events.lock().unwrap(),
            [
                PlatformEvent::BusyChanged(true),
                PlatformEvent::BusyChanged(false),
                PlatformEvent::BusyChanged(true),
                PlatformEvent::BusyChanged(false),
            ]
        );
    }
}

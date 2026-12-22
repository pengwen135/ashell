//! A queued position can be replaced only until a boundary or dequeue.
//! The reader takes the value under the same cell lock as the producer.
use super::*;
type Cell = Arc<Mutex<Option<Value>>>;
pub(super) struct Sender {
    tx: mpsc::Sender<Cell>,
    tail: Mutex<Option<Cell>>,
    space: Arc<Notify>,
}
pub(super) struct Receiver(mpsc::Receiver<Cell>, Arc<Notify>);
pub(super) fn channel(size: usize) -> (Sender, Receiver) {
    let (tx, rx) = mpsc::channel(size);
    let space = Arc::new(Notify::new());
    (
        Sender {
            tx,
            tail: Mutex::new(None),
            space: space.clone(),
        },
        Receiver(rx, space),
    )
}
impl Sender {
    pub(super) async fn ready(&self) {
        // Leave capacity for releases, slot returns and frame ACKs from the pump.
        let n = 17.min(1 + self.tx.max_capacity() / 4);
        while self.tx.capacity() < n {
            tokio::select! {_=self.space.notified()=>{},_=self.tx.closed()=>break}
        }
    }
    pub(super) fn try_send(&self, v: Value) -> Result<(), ()> {
        let mut tail = self.tail.lock().unwrap();
        let moving = v["type"] == "mouse" && v["payload"]["flags"] == 0x800;
        if moving {
            if let Some(last) = tail.as_ref() {
                let mut cell = last.lock().unwrap();
                if cell.is_some() {
                    *cell = Some(v);
                    return Ok(());
                }
            }
        }
        let cell = Arc::new(Mutex::new(Some(v)));
        self.tx.try_send(cell.clone()).map_err(|_| ())?;
        *tail = moving.then_some(cell);
        Ok(())
    }
    pub(super) async fn send(&self, v: Value) -> Result<(), ()> {
        let permit = self.tx.reserve().await.map_err(|_| ())?;
        let mut tail = self.tail.lock().unwrap();
        *tail = None;
        permit.send(Arc::new(Mutex::new(Some(v))));
        Ok(())
    }
}
impl Receiver {
    #[cfg(test)]
    pub(super) fn close(&mut self) {
        self.0.close();
    }

    pub(super) async fn recv(&mut self) -> Option<Value> {
        let cell = self.0.recv().await?;
        self.1.notify_one();
        let v = cell.lock().unwrap().take();
        v
    }
    #[cfg(test)]
    pub(super) fn try_recv(&mut self) -> Result<Value, mpsc::error::TryRecvError> {
        let cell = self.0.try_recv()?;
        self.1.notify_one();
        let v = cell.lock().unwrap().take().unwrap();
        Ok(v)
    }
}

#[test]
fn stalled_consumer_preserves_input_and_receipt_boundaries() {
    let (tx, mut rx) = channel(256);
    let mut expected = Vec::new();
    for i in 0..120 {
        for x in [0, i] {
            tx.try_send(json!({"type":"mouse","payload":{"flags":2048,"x":x}}))
                .unwrap();
        }
        expected.push(json!({"type":"mouse","payload":{"flags":2048,"x":i}}));
        let edge = if i % 2 == 0 {
            json!({"type":"key","payload":{"down":false}})
        } else {
            json!({"type":"mouse","payload":{"flags":632}})
        };
        tx.try_send(edge.clone()).unwrap();
        expected.push(edge);
    }
    assert_eq!(tx.tx.capacity(), 16);
    for kind in ["releaseAll", "ack", "sharedRelease"] {
        let v = json!({"type":kind});
        tx.try_send(v.clone()).unwrap();
        expected.push(v);
    }
    for v in expected {
        assert_eq!(rx.try_recv().unwrap(), v)
    }
    assert!(rx.try_recv().is_err());
}

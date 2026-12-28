use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use tauri::ipc::Channel;

/// The first value is always the ID of the transaction
#[derive(Clone, Serialize)]
#[serde(tag = "event", content = "data")]
pub enum TransactionMessage {
	Finished(u32, Value),
	Error(u32, String, Value),
	Data(u32, Value),
	Status(u32, String),
	Progress(u32, u16),
	ResetProgress((u32,)),
}

/// Sends the messages to the interface, or keeps them until it is loaded
#[derive(Default)]
pub struct Messages(Mutex<Interface>);
#[derive(Default)]
struct Interface {
	channel: Option<Channel<TransactionMessage>>,
	waiting: Vec<TransactionMessage>,
}
impl Messages {
	pub fn send(&self, message: TransactionMessage) {
		let mut interface = self.0.lock();
		match &interface.channel {
			Some(channel) => {
				if let Err(err) = channel.send(message) {
					eprintln!("A message didn't reach the interface: {err}");
				}
			}
			None => interface.waiting.push(message),
		}
	}

	/// The interface connects again when it is reloaded
	pub fn connect(&self, channel: Channel<TransactionMessage>) {
		let mut interface = self.0.lock();
		for message in std::mem::take(&mut interface.waiting) {
			let _ = channel.send(message);
		}
		interface.channel = Some(channel);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::Arc;
	use tauri::ipc::InvokeResponseBody;

	#[test]
	fn messages_wait_for_the_interface() {
		let interface = || {
			let received = Arc::new(Mutex::new(Vec::new()));
			let messages = received.clone();
			let channel = Channel::new(move |body| {
				if let InvokeResponseBody::Json(json) = body {
					messages.lock().push(json);
				}
				Ok(())
			});
			(channel, received)
		};

		let messages = Messages::default();
		messages.send(TransactionMessage::Status(7, "early".to_string()));
		messages.send(TransactionMessage::Data(7, serde_json::json!(["a", null])));

		let (channel, received) = interface();
		messages.connect(channel);
		messages.send(TransactionMessage::ResetProgress((7,)));
		assert_eq!(
			*received.lock(),
			[
				r#"{"event":"Status","data":[7,"early"]}"#,
				r#"{"event":"Data","data":[7,["a",null]]}"#,
				r#"{"event":"ResetProgress","data":[7]}"#,
			]
		);

		let (reloaded, received_after_reload) = interface();
		messages.connect(reloaded);
		messages.send(TransactionMessage::Progress(7, 10));
		assert_eq!(received.lock().len(), 3);
		assert_eq!(*received_after_reload.lock(), [r#"{"event":"Progress","data":[7,10]}"#]);
	}
}

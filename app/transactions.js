import { Channel, invoke } from '@tauri-apps/api/core';
import { _ } from 'svelte-i18n';
import { get, writable } from 'svelte/store';

let transactions = {};

const tasks = writable([]);
const taskHeight = 49;
const tasks1080p = 4;
const ratio = (taskHeight * tasks1080p) / 1027;
const tasksMax = writable(4);
function resize() {
	tasksMax.set(Math.max(
		Math.round(
			(window.outerHeight * ratio) / taskHeight
		),
		2
	));
}
window.addEventListener('resize', resize);
resize();

function pushTask(transaction, text) {
	tasks.update(tasks => [...tasks, { transaction, text, expired: false }]);
}
export function taskMessage(msg) {
	pushTask(null, msg);
}

export function taskError(error) {
	new Transaction(-1, () => '').setError(error);
}

let orphanQueue = [];
let orphanedTransactions = {};
function checkOrphanQueue(transaction, id) {
	let i = 0;
	while (i < orphanQueue.length) {
		const orphan = orphanQueue[i];
		if (orphan[1][0] === id) {
			orphanQueue.splice(i, 1);
			orphan[1][0] = transaction;
			fireTransactionEvent(orphan[0], orphan[1]);
		} else {
			i++;
		}
	}
}

const dedup = {};

class Transaction {
	constructor(id, TASK_statusTextFn, TASK_label) {
		if (id === null || id == undefined) return;

		if (id !== -1 && id in dedup) {
			console.log('DUPLICATE TRANSACTION ID: ' + id);
		} else {
			dedup[id] = true;
		}

		this.id = id;
		this.label = TASK_label;
		this.callbacks = [];
		this.progress = 0;
		this.finished = false;
		this.cancelled = false;
		this.cancellable = true;
		this.unconsumedEvents = [];

		transactions[id] = this;

		if (TASK_statusTextFn) pushTask(this, TASK_statusTextFn);

		if (id in orphanedTransactions) {
			delete orphanedTransactions[id];
			// Let the caller attach its listeners first, or it would miss a task that failed immediately
			queueMicrotask(() => checkOrphanQueue(this, id));
		}
	}

	static get(id) {
		return transactions[id];
	}

	listen(callback) {
		this.callbacks.push(callback);

		if (this.callbacks.length === 1) {
			for (let i = 0; i < this.unconsumedEvents.length; i++) {
				callback(this.unconsumedEvents[i]);
			}
		}

		return this;
	}

	emit(event) {
		if (this.callbacks.length === 0) {
			this.unconsumedEvents.push(event);
		} else {
			for (let i = 0; i < this.callbacks.length; i++) {
				this.callbacks[i](event);
			}
		}
		return this;
	}

	cancel() {
		if (this.cancelled || this.finished || !this.cancellable) return;

		this.cancelled = true;
		this.emit({ cancelled: true });
		delete transactions[this.id];

		invoke('cancel_transaction', { id: this.id });

		return this;
	}

	setFinished(data) {
		this.finished = true;
		if (this.progress < 100) {
			this.progress = 100;
			this.emit({ progress: 100 });
		}
		this.emit({ finished: true, data });
		delete transactions[this.id];

		return this;
	}

	setError(msg, data) {
		this.error = [msg, data];
		this.emit({ error: msg, data });
		delete transactions[this.id];

		return this;
	}

	setData(data) {
		if (data?.unexpectedFiles) {
			this.unexpectedFiles = data.unexpectedFiles;
			return this;
		}
		this.emit({ stream: true, data });
		return this;
	};

	setStatus(msg) {
		this.status = msg;
		if (msg === 'PUBLISH_STARTING') this.cancellable = false; // Steam can't take an upload back
		this.emit({ msg });

		return this;
	}

	setProgress(progress) {
		if (progress !== this.progress) {
			this.progressInt = progress;
			this.progress = progress / 100;
			this.emit({ progress: this.progress });
		}

		return this;
	}
}

const transactionEvents = {
	ResetProgress: ([ transaction ]) => transaction.setProgress(0),
	Progress: ([ transaction, progress ]) => {
		if (progress > (transaction.progressInt ?? 0)) transaction.setProgress(progress);
	},
	Finished: ([ transaction, data ]) => transaction.setFinished(data),
	Error: ([ transaction, msg, data ]) => transaction.setError(msg, data),
	Status: ([ transaction, msg ]) => transaction.setStatus(msg),
	Data: ([ transaction, data ]) => transaction.setData(data),
};
function fireTransactionEvent(event, data) {
	transactionEvents[event](data);
}
function receiveTransactionEvent(event, data) {
	const transaction = Transaction.get(data[0]);
	if (transaction) {
		data[0] = transaction;
		fireTransactionEvent(event, data);
	} else {
		orphanedTransactions[data[0]] = true;
		orphanQueue.push([event, data]);
	}
}

const channel = new Channel();
channel.onmessage = ({ event, data }) => receiveTransactionEvent(event, data);
invoke('transaction_channel', { channel });

/** Warns about the extracted files of a type that the Workshop doesn't allow, such as programs */
function describeUnexpectedFiles({ unexpectedFiles }) {
	return get(_)('unexpected_files', { values: { n: unexpectedFiles.length, file: unexpectedFiles[0] } });
}

export { Transaction, describeUnexpectedFiles, tasks, taskHeight, tasksMax }

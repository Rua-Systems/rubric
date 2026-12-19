// A fake language server for Rubric's protocol tests. It speaks LSP over
// stdio and does just enough to check the client:
// - diagnostics for every "bad" in a document (UTF-16 positions)
// - completion, hover, definition and formatting answers
// - "SLOW" in a document delays completion by 3 seconds
// - "CRASH_NOW" in a document makes the server exit with code 3
// - it starts a child process, to check that stopping ends the whole tree
// Every handled message is logged as a JSON line to FAKE_LSP_LOG.
"use strict";
const fs = require("fs");
const { spawn } = require("child_process");

const logFile = process.env.FAKE_LSP_LOG;
function log(entry) {
	if (logFile) fs.appendFileSync(logFile, JSON.stringify({ pid: process.pid, ...entry }) + "\n");
}

const child = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore" });
log({ event: "child", child: child.pid });

const docs = new Map();
let nextId = 1000;
let buffer = Buffer.alloc(0);

function send(message) {
	const body = Buffer.from(JSON.stringify({ jsonrpc: "2.0", ...message }), "utf8");
	process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
	process.stdout.write(body);
}

function utf16Position(text, index) {
	const before = text.slice(0, index);
	const line = before.split("\n").length - 1;
	const start = before.lastIndexOf("\n") + 1;
	return { line, character: index - start };
}

function publish(uri) {
	const doc = docs.get(uri);
	const diagnostics = [];
	let index = doc.text.indexOf("bad");
	while (index >= 0) {
		diagnostics.push({
			range: { start: utf16Position(doc.text, index), end: utf16Position(doc.text, index + 3) },
			severity: 1,
			source: "fake",
			message: "bad word",
		});
		index = doc.text.indexOf("bad", index + 3);
	}
	send({ method: "textDocument/publishDiagnostics", params: { uri, version: doc.version, diagnostics } });
}

function check(uri) {
	if (docs.get(uri).text.includes("CRASH_NOW")) {
		log({ event: "crash" });
		process.exit(3);
	}
}

function handle(message) {
	const { id, method, params } = message;
	if (method) log({ event: method, params });
	switch (method) {
		case "initialize":
			send({
				id,
				result: {
					capabilities: {
						textDocumentSync: 1,
						completionProvider: { triggerCharacters: ["."] },
						hoverProvider: true,
						definitionProvider: true,
						documentFormattingProvider: true,
					},
					serverInfo: { name: "fake-lsp" },
				},
			});
			return;
		case "initialized":
			send({ id: nextId++, method: "workspace/configuration", params: { items: [{ section: "fake" }] } });
			return;
		case "textDocument/didOpen":
			docs.set(params.textDocument.uri, { text: params.textDocument.text, version: params.textDocument.version });
			check(params.textDocument.uri);
			publish(params.textDocument.uri);
			return;
		case "textDocument/didChange": {
			const doc = docs.get(params.textDocument.uri);
			doc.text = params.contentChanges[params.contentChanges.length - 1].text;
			doc.version = params.textDocument.version;
			check(params.textDocument.uri);
			publish(params.textDocument.uri);
			return;
		}
		case "textDocument/didClose":
			docs.delete(params.textDocument.uri);
			return;
		case "textDocument/completion": {
			const doc = docs.get(params.textDocument.uri);
			const answer = () =>
				send({
					id,
					result: {
						isIncomplete: false,
						items: [
							{ label: "fakeItem", detail: `version ${doc.version}`, kind: 3 },
							{ label: "ğüşItem", insertText: "ğüş($1)", insertTextFormat: 2 },
						],
					},
				});
			if (doc.text.includes("SLOW")) setTimeout(answer, 3000);
			else answer();
			return;
		}
		case "textDocument/hover": {
			const doc = docs.get(params.textDocument.uri);
			send({
				id,
				result: {
					contents: { kind: "markdown", value: `**fake** version ${doc.version} line ${params.position.line}` },
				},
			});
			return;
		}
		case "textDocument/definition": {
			const doc = docs.get(params.textDocument.uri);
			const index = doc.text.indexOf("target");
			const start = utf16Position(doc.text, index);
			send({
				id,
				result: [{ uri: params.textDocument.uri, range: { start, end: { line: start.line, character: start.character + 6 } } }],
			});
			return;
		}
		case "textDocument/formatting": {
			const doc = docs.get(params.textDocument.uri);
			const lines = doc.text.split("\n");
			const edits = [];
			lines.forEach((line, number) => {
				const trimmed = line.replace(/[ \t]+$/, "");
				if (trimmed.length !== line.length) {
					edits.push({
						range: {
							start: { line: number, character: trimmed.length },
							end: { line: number, character: line.length },
						},
						newText: "",
					});
				}
			});
			send({ id, result: edits });
			return;
		}
		case "$/cancelRequest":
			return;
		case "shutdown":
			send({ id, result: null });
			return;
		case "exit":
			process.exit(0);
			return;
		default:
			if (id !== undefined && method) send({ id, error: { code: -32601, message: `no ${method}` } });
			else if (id !== undefined) log({ event: "response", id, result: message.result });
	}
}

process.stdin.on("data", (chunk) => {
	buffer = Buffer.concat([buffer, chunk]);
	for (;;) {
		const end = buffer.indexOf("\r\n\r\n");
		if (end < 0) return;
		const header = buffer.slice(0, end).toString("ascii");
		const match = /Content-Length: (\d+)/i.exec(header);
		const length = Number(match[1]);
		if (buffer.length < end + 4 + length) return;
		const body = buffer.slice(end + 4, end + 4 + length).toString("utf8");
		buffer = buffer.slice(end + 4 + length);
		handle(JSON.parse(body));
	}
});
process.stdin.on("end", () => process.exit(0));

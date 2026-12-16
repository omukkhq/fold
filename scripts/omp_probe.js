// Loaded only inside omp_probe.py's private filesystem. No HTTP transport.
import { AssistantMessageEventStream } from "@oh-my-pi/pi-ai";
import { appendFileSync, mkdirSync, writeFileSync } from "node:fs";

const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };

function streamSimple(model, context) {
    const last = context.messages.at(-1);
    const text = last.content.at(-1).text;
    const message = {
        role: "assistant", provider: model.provider, model: model.id, api: model.api,
        timestamp: Date.now(), stopReason: "stop",
        usage: { input: 11, output: 3, cacheRead: 2, cacheWrite: 1, totalTokens: 17,
            cost: { ...cost, total: 0 } },
    };
    if (last.role === "toolResult") {
        message.content = [{ type: "text", text: last.isError ? "refused" : text }];
    } else if (["first", "before", "after"].includes(text)) {
        if (!context.tools.some(tool => tool.name === "probe_echo")) throw Error("Missing host tool");
        message.stopReason = "toolUse";
        message.content = [{ type: "toolCall", id: text, name: "probe_echo", arguments: { text } }];
    } else if (["deny", "dialog", "restricted", "headless"].includes(text)) {
        const path = text === "restricted" ? "/home/restricted/forbidden" : "/home/forbidden";
        // Positive control in the same process and mount namespace as the tool.
        if (text === "restricted") mkdirSync("/home/restricted");
        writeFileSync(path, text);
        message.stopReason = "toolUse";
        message.content = [{ type: "toolCall", id: text, name: "write",
            arguments: { path, content: "forbidden" } }];
    } else if (text === "large") {
        // Exceed the physical frame limit without triggering repetition detection.
        const payload = Array.from({ length: 160000 }, (_, i) => String(i).padStart(6, "0") + " ");
        message.content = [{ type: "text", text: payload.join("") }];
    } else if (text === "second") {
        message.content = [{ type: "text", text: "second reply" }];
    } else {
        throw Error("Unexpected prompt");
    }
    const stream = new AssistantMessageEventStream();
    stream.push({ type: "start", partial: { ...message, content: [] } });
    const event = { contentIndex: 0, partial: message };
    const [block] = message.content;
    if (block.type === "toolCall") {
        stream.push({ type: "toolcall_start", ...event });
        stream.push({ type: "toolcall_delta", ...event, delta: JSON.stringify(block.arguments) });
        stream.push({ type: "toolcall_end", ...event, toolCall: block });
    } else {
        stream.push({ type: "text_start", ...event });
        stream.push({ type: "text_delta", ...event, delta: block.text });
        stream.push({ type: "text_end", ...event, content: block.text });
    }
    stream.push({ type: "done", reason: message.stopReason, message });
    stream.end();
    return stream;
}

export default function (pi) {
    pi.registerProvider("fold-probe", {
        // 19.7.0 rejects auth: none in registerProvider. Required metadata only:
        // streamSimple takes no credentials and never creates a client.
        apiKey: "unused-by-extension",
        api: "fold-probe-stream", baseUrl: "https://probe.invalid/", streamSimple,
        models: [{ id: "scripted", name: "Scripted", reasoning: false, input: ["text"],
            cost, contextWindow: 4000000, maxTokens: 1000000 }],
    });
    function record(event) {
        appendFileSync("/home/approvals", JSON.stringify(event) + "\n");
    }
    pi.on("tool_approval_requested", (event, ctx) => {
        const { approvalId, toolCallId, answerable } = event;
        const accepted = toolCallId === "dialog" ? null : ctx.resolveToolApproval(approvalId, "deny");
        record({ approvalId, toolCallId, answerable, accepted });
    });
    pi.on("tool_approval_resolved", (event, ctx) => {
        const { approvalId, toolCallId, toolName, approved, by } = event;
        record({ approvalId, toolCallId, toolName, approved, by,
            replay: ctx.resolveToolApproval(approvalId, "deny") });
    });
}

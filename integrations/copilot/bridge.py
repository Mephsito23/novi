"""Optional Microsoft Copilot SDK adapter. Adapted from FreeHand copilot_bridge.py
(Microsoft Corporation, MIT; see LICENSE-FreeHand). No SDK-side tool handlers.
"""
from __future__ import annotations

import asyncio
import contextlib
import json
import os
from pathlib import Path
import sys
from typing import Any, Callable

class CopilotError(Exception):
    pass


def history(items: list[dict]) -> list[dict]:
    events = []
    for index, item in enumerate(items):
        role, content = item.get("role"), item.get("content") or ""
        attachments = []
        if isinstance(content, list):
            text = []
            for part in content:
                if part.get("type") == "text":
                    text.append(part.get("text", ""))
                elif part.get("type") == "image_url":
                    url = (part.get("image_url") or {}).get("url", "")
                    if not url.startswith("data:") or ";base64," not in url:
                        raise CopilotError("Copilot image inputs must be inline data URLs, not remote URLs or paths.")
                    head, data = url.split(";base64,", 1)
                    attachments.append({"type": "blob", "mimeType": head[5:], "data": data,
                                        "displayName": "image"})
                else:
                    raise CopilotError("Unsupported Copilot message content; use text or inline images.")
            content = "".join(text)
        if role == "user":
            events.append({"type": "user.message", "data": {"content": content, "attachments": attachments}})
        elif role == "assistant":
            calls = [{"toolCallId": c["id"], "name": c["function"]["name"],
                      "arguments": json.loads(c["function"].get("arguments") or "{}")}
                     for c in item.get("tool_calls") or []]
            events.append({"type": "assistant.message", "data": {"messageId": f"novi-{index}",
                           "content": content, "toolRequests": calls}})
            events.extend({"type": "tool.execution_start", "data": {"toolCallId": c["toolCallId"],
                           "toolName": c["name"], "arguments": c["arguments"]}} for c in calls)
        elif role == "tool":
            events.append({"type": "tool.execution_complete", "data": {"toolCallId": item["tool_call_id"],
                           "success": True, "result": {"content": content}}})
        else:
            raise CopilotError("Unsupported Copilot transcript role; expected user, assistant or tool.")
    return events


def check_policy(snapshot: Any) -> None:
    data = snapshot if isinstance(snapshot, dict) else snapshot.to_dict() if snapshot is not None else None
    if (not data or data.get("failClosed", True) or data.get("managedKeys")
            or data.get("bypassPermissionsDisabled") or data.get("policyHelperFailure")
            or data.get("sandboxEnabledByUndeterminedPolicy")):
        raise CopilotError("This Copilot connection has managed settings or unresolved policy. "
                           "novi's external tool loop cannot enforce those controls; use an approved "
                           "Copilot client instead.", 403)


class Turn:
    def __init__(self, emit: Callable[[dict], Any]):
        self.emit = emit
        self.done = asyncio.Event()
        self.messages: list[dict] = []
        self.usage: dict | None = None
        self.window: int | None = None
        self.context: int | None = None
        self.error: CopilotError | None = None
        self.finish = ""
        self.refusal = False
        self.active = False
        self.complete = False

    def event(self, event: Any) -> None:
        event = event if isinstance(event, dict) else event.to_dict()
        kind, data = event.get("type"), event.get("data") or {}
        if event.get("agentId") or data.get("agentId"):
            return
        if kind == "session.usage_info":
            # This event can precede turn_start. Ignore invalid samples, not a previously valid limit.
            limit = data.get("tokenLimit")
            if type(limit) is int and limit > 0:
                self.window = min(self.window, limit) if self.window else limit
        if kind == "assistant.turn_start":
            self.active = True
        if kind == "session.managed_settings_resolved":
            try:
                check_policy(data)
            except CopilotError as exc:
                self.error = exc
                self.done.set()
        if not self.active and kind != "session.error":
            return
        if kind == "assistant.message_delta":
            self.emit({"event": "response.output_text.delta", "data": {"delta": data.get("deltaContent", "")}})
        elif kind == "assistant.message":
            self.messages.append(data)
        elif kind == "assistant.usage":
            self.usage = {"input_tokens": data.get("inputTokens") or 0,
                          "output_tokens": data.get("outputTokens") or 0,
                          "input_tokens_details": {"cached_tokens": data.get("cacheReadTokens") or 0,
                                                   "cache_write_tokens": data.get("cacheWriteTokens") or 0}}
            self.finish = data.get("finishReason") or ""
            self.refusal = bool(data.get("contentFilterTriggered")) or self.finish == "content_filter"
        elif kind == "session.error":
            # The deliberate one-turn SDK limit is the handoff to novi, not a failed model response.
            if data.get("errorType") == "max_tool_turns" and self.complete:
                return
            status = data.get("statusCode") or 400
            # Service exceptions can contain headers, URLs or tokens. Only a fixed explanation crosses the pipe.
            self.error = CopilotError("Copilot could not complete the request. Check the selected model, "
                                      "subscription, organization policies and network.", status)
            self.done.set()
        elif kind == "session.idle":
            self.done.set()
        if self.messages and self.usage is not None:
            last = self.messages[-1]
            if (last.get("chunkIndex") or 0) + 1 >= (last.get("chunkCount") or 1):
                self.complete = True
                self.done.set()

    def result(self, model: str) -> dict:
        if self.error:
            raise self.error
        extra = {}
        if self.window is not None:
            extra["_provider_context_window"] = self.window
        if self.context is not None:
            extra["_provider_context_tokens"] = self.context
        if self.refusal:
            return {"output": {}, "usage": self.usage or {}, "status": "completed", "model": model,
                    "refusal": {"type": "content_filter"}, **extra}
        if not self.complete:
            raise CopilotError("Copilot ended the request without an assistant response.")
        calls, seen = [], set()
        for message in self.messages:
            for call in message.get("toolRequests") or []:
                if call["toolCallId"] not in seen:
                    seen.add(call["toolCallId"])
                    calls.append({"id": call["toolCallId"], "type": "function", "function": {
                        "name": call["name"], "arguments": json.dumps(call.get("arguments") or {})}})
        output = {"role": "assistant", "content": "".join(m.get("content") or "" for m in self.messages)}
        if calls:
            output["tool_calls"] = calls
        return {"output": output, "usage": self.usage or {}, "model": model,
                "status": "incomplete" if self.finish in ("length", "max_tokens") else "completed",
                "incomplete_details": {"reason": "max_output_tokens"} if self.finish in ("length", "max_tokens")
                else None, **extra}


def options() -> dict:
    # Disable all ambient instruction/tool discovery: the existing novi prompt and tool schemas are authoritative.
    return {"enable_config_discovery": False, "instructions": {"skip_custom_instructions": True},
            "hooks": {"enable_repository_hooks": False, "enable_host_hooks": False},
            "state": {"infinite_sessions": {"enabled": False}, "memory": {"enabled": False},
                      "enable_cross_session_store": False, "skip_embedding_retrieval": True},
            "skills": {"enabled": False}, "execution": {"max_tool_turns": 1,
            "autopilot": {"continuation_enabled": False, "max_continues": 0}},
            "github": {"fetch_managed_settings": True}, "events": {"streaming": True}}


async def call(client: Any, sdk: Any, request: dict, emit: Callable[[dict], Any]) -> dict:
    from copilot.tools import Tool
    turn = Turn(emit)
    params = options()
    params.update(model=request["model"], system_message={"mode": "replace", "content": request["prompt"]},
                  tools={"definitions": [Tool(name=t["name"], description=t["description"],
                         parameters=t["parameters"], handler=None, defer="never", overrides_built_in_tool=True)
                         for t in request["tools"]],
                         "available_tools": [f"custom:{t['name']}" for t in request["tools"]]})
    if request.get("effort"):
        model = next((m for m in await client.list_models() if m.id == request["model"]), None)
        supports = model.capabilities.supports if model is not None else None
        if supports is not None and supports.reasoning_effort:
            params.setdefault("inference", {})["reasoning_effort"] = request["effort"]
    session = await client.create_session(**params)
    unsubscribe = session.on(turn.event)
    try:
        check_policy(await session.rpc.managed_settings.get())
        imported = sdk.SessionHistoryImportConversationRequest.from_dict({"events": history(request["items"])})
        await session.rpc.history.import_conversation(imported)
        # Only the imported history reflects what novi will send again. Usage after SDK compaction
        # describes a shorter, disposable conversation. This experimental RPC may not be available.
        with contextlib.suppress(Exception):
            info = (await session.rpc.metadata.get_context_attribution(timeout=1)).context_attribution
            if info and type(info.prompt_token_limit) is int and info.prompt_token_limit > 0:
                turn.window = info.prompt_token_limit
                if type(info.total_tokens) is int and info.total_tokens > 0:
                    turn.context = info.total_tokens
        await session.rpc.send_messages(sdk.SendMessagesRequest(messages=[], max_tool_turns=1))
        await turn.done.wait()
        check_policy(await session.rpc.managed_settings.get())
        return turn.result(request["model"])
    finally:
        unsubscribe()
        # A declaration-only tool has no handler. Abort it rather than submitting a made-up tool result.
        with contextlib.suppress(Exception):
            await asyncio.wait_for(session.abort(), 5)
        with contextlib.suppress(Exception):
            await asyncio.wait_for(client.delete_session(session.session_id), 5)



async def device_login(client, sdk, emit):
    # SDK 2.0.6 exposes plaintext consent only through its server RPC.
    from copilot._generated.rpc import _InternalServerRpc
    api = _InternalServerRpc(await client._started_client()).account.device_code_login
    flow = await api._begin(sdk.AccountDeviceCodeLoginBeginRequest(host="https://github.com"))
    step, consent = flow.step, False
    try:
        while True:
            data = step.to_dict()
            kind, outcome = data.get("kind"), (data.get("result") or {}).get("status")
            if kind == "completed" and outcome == "completed":
                flow = None
                return
            answer = None
            if outcome == "needs-plaintext-consent" and not consent:
                answer = consent = True
            elif kind == "device-code" and data.get("verificationUri", "").rstrip("/") == "https://github.com/login/device":
                emit({"login": {"code": data["userCode"]}})
            elif kind != "awaiting":
                raise CopilotError("Device login failed")
            step = await api._advance(sdk.AccountDeviceCodeLoginAdvanceRequest(
                flow_id=flow.flow_id, allow_plaintext=answer))
    finally:
        if flow is not None:
            with contextlib.suppress(Exception):
                await api._cancel(sdk.AccountDeviceCodeLoginRequest(flow_id=flow.flow_id))


async def main(emit):
    from copilot import CopilotClient, RuntimeConnection
    import copilot.rpc as sdk
    request = json.loads(sys.stdin.readline())
    client = CopilotClient(mode="empty", runtime=RuntimeConnection.for_inprocess(
        base_directory=str(Path.home() / ".novi" / "copilot-sdk")))
    try:
        if request["operation"] in ("login", "logout"):
            if request["operation"] == "login":
                if request.get("allow_plaintext") is not True:
                    raise CopilotError("Storage not authorized")
                await device_login(client, sdk, emit)
            else:
                await client.start()
                await client.rpc.account.logout_current()
            emit({"result": {"authenticated": (await client.get_auth_status()).is_authenticated}})
            return
        if not (await client.get_auth_status()).is_authenticated:
            raise CopilotError("Not authenticated")
        if request["operation"] == "models":
            result = {"data": [{"id": m.id} for m in await client.list_models()]}
        else:
            result = await call(client, sdk, request, emit)
        emit({"result": result})
    finally:
        await client.stop()


if __name__ == "__main__":
    output = sys.stdout
    with open(os.devnull, "w") as sink, contextlib.redirect_stdout(sink):
        def emit(message):
            output.write(json.dumps(message) + "\n")
            output.flush()
        try:
            asyncio.run(main(emit))
        except Exception:
            # No exception text: SDK errors may include headers or credentials.
            emit({"error": True})

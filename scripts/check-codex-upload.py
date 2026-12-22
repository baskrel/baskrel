"""Run the bundled Codex app-server against the opt-in Rust stdio example.

Use trusted local executables only. The temporary PNG is supplied to the example
outside MCP. Injecting the same image into synthetic history tests direct dispatch
without starting a model turn or changing the user's Codex configuration.
"""
import argparse
import base64
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile

PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
)


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def observe(server, image, report):
    """Forward requests unchanged. The example writes responses directly to stdout."""
    with subprocess.Popen([server, image], stdin=subprocess.PIPE) as child:
        for line in sys.stdin.buffer:
            request = json.loads(line)
            method = request["method"]
            params = request.get("params", {})
            if method == "initialize":
                report.write_text(params["protocolVersion"] + "\n")
            if method == "tools/call":
                name = params["name"]
                args = params["arguments"]
                meta = params.get("_meta", {})
                require(set(params) <= {"name", "arguments", "_meta"}, "Extra MCP input")
                require(set(meta) <= {"threadId", "progressToken"}, "Unexpected call metadata")
                require(isinstance(meta.get("progressToken", 0), int)
                        and len(meta.get("threadId", "")) <= 128, "Unexpected call metadata")
                if name == "attachments.current":
                    require(args == {}, "Unexpected data in attachment discovery")
                else:
                    require(name == "attachments.upload" and set(args) == {"target", "attachment"}
                            and args["target"] == 42 and re.fullmatch("[0-9a-f]{64}", args["attachment"]),
                            "Unexpected data in upload request")
                with report.open("a") as log:
                    print(name, *sorted(meta), file=log)
            child.stdin.write(line)
            child.stdin.flush()


def timeout(*_):
    raise TimeoutError("Codex app-server did not respond")


def exercise(process, root):
    def rpc(number, method, **params):
        request = {"method": method, "params": params}
        if number:
            request["id"] = number
        print(json.dumps(request), file=process.stdin, flush=True)
        if not number:
            return
        for line in process.stdout:
            message = json.loads(line)
            if message.get("id") == number:
                require("result" in message, f"{method} failed in Codex")
                return message["result"]
        raise RuntimeError(f"Codex exited during {method}")

    rpc(1, "initialize", clientInfo={"name": "upload_probe", "version": "1"},
        capabilities={"experimentalApi": True})
    rpc(None, "initialized")
    session = rpc(2, "thread/start", cwd=str(root), ephemeral=True,
                  sandbox="read-only", approvalPolicy="never")
    thread = session["thread"]["id"]
    image = "data:image/png;base64," + base64.b64encode(PNG).decode()
    rpc(3, "thread/inject_items", threadId=thread, items=[{
        "type": "message", "role": "user",
        "content": [{"type": "input_image", "image_url": image}],
    }])

    def call(number, tool, arguments):
        return rpc(number, "mcpServer/tool/call", threadId=thread,
                   server="probe", tool=tool, arguments=arguments)

    def check_payload(reply, expected):
        content = reply.get("content", [])
        require(len(content) == 1 and content[0].get("type") == "text"
                and json.loads(content[0]["text"]) == expected
                and reply.get("structuredContent") == expected,
                "Text and structured MCP results must expose only the expected values")

    found = call(4, "attachments.current", {})
    handle = found.get("structuredContent", {}).get("attachment", "")
    require(not found.get("isError") and re.fullmatch("[0-9a-f]{64}", handle),
            "Expected a scoped attachment handle")
    check_payload(found, {"attachment": handle})
    args = {"target": 42, "attachment": handle}
    staged = call(5, "attachments.upload", args)
    require(not staged.get("isError") and staged.get("structuredContent") == {"asset": 7},
            "Expected a staged asset")
    check_payload(staged, {"asset": 7})
    require(call(6, "attachments.upload", args).get("isError") is True,
            "Replayed upload was accepted")


def run(root, codex, server):
    image, report = root / "fixture.png", root / "observed"
    image.write_bytes(PNG)
    home = root / "home"
    home.mkdir()
    env = dict(HOME=str(home), CODEX_HOME=str(home), TMPDIR=str(root), PATH="/usr/bin:/bin")
    observer = ["-I", str(Path(__file__).resolve()), "--observe", server, str(image), str(report)]
    command = [codex, "app-server", "--stdio"]
    for key, value in {
        "mcp_servers.probe.command": sys.executable,
        "mcp_servers.probe.args": observer,
        "model_provider": "offline",
        "model_providers.offline.name": "offline",
        "model_providers.offline.base_url": "http://127.0.0.1:1/v1",
        "model_providers.offline.wire_api": "responses",
        "features.apps": False,
        "check_for_update_on_startup": False,
        "analytics.enabled": False,
        "feedback.enabled": False,
    }.items():
        command.extend(["-c", key + "=" + json.dumps(value)])
    with subprocess.Popen(command, cwd=root, env=env, text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        signal.signal(signal.SIGALRM, timeout)
        signal.alarm(30)
        try:
            exercise(process, root)
        finally:
            signal.alarm(0)
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                raise RuntimeError("Codex app-server did not stop") from None
    version, *calls = report.read_text().splitlines()
    require(len(calls) == 3, "Missing wire observations")
    print(f"MCP {version}. Explicit handle staged once and replay denied.")
    print("\n".join(calls))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--observe"]:
        observe(sys.argv[2], sys.argv[3], Path(sys.argv[4]))
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--codex", required=True, type=Path)
        parser.add_argument("--server", required=True, type=Path)
        args = parser.parse_args()
        with tempfile.TemporaryDirectory(prefix="upload-") as temp:
            run(Path(temp).resolve(), str(args.codex.resolve()), str(args.server.resolve()))

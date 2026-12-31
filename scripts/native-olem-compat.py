"""用 Codey 测试生成的实际启动参数验证 Codex、Olem 和会话钩子。"""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

spec = importlib.util.spec_from_file_location("compat", Path(__file__).with_name("native-codex-compat.py"))
compat = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compat)
TOOLS = {"olem_explore", "olem_impact", "olem_apply", "olem_verify", "olem_code_mode"}


def expected_tools(version):
    return TOOLS | {"olem_exec"} if version.startswith("0.2.") else TOOLS


def project(root, env, value):
    (root / "src").mkdir(parents=True)
    subprocess.run(["git", "init", "-q"], env=env, cwd=root, check=True)
    (root / "Cargo.toml").write_text('[package]\nname="sample"\nversion="1.0.0"\nedition="2021"\n')
    (root / "src/lib.rs").write_text(
        "pub mod a;\npub mod b;\n#[test] fn check() { assert_eq!(a::first()+b::second(), 7); }\n")
    for module, name in [("a", "first"), ("b", "second")]:
        body = f"pub fn {name}() -> i32 {{ {value} }}\n" + "".join(
            f"// {module} sample content long enough to track repeated reads, line {i}\n" for i in range(60))
        (root / f"src/{module}.rs").write_text(body)


class Mcp(compat.Client):
    def send(self, value):
        super().send({"jsonrpc": "2.0", **value})

    def initialize(self, roots=()):
        capabilities = {"roots": {"listChanged": True}} if roots else {}
        info = self.rpc("initialize", {"protocolVersion": "2025-11-25", "capabilities": capabilities,
                                       "clientInfo": {"name": "codex", "version": "1.0"}})
        self.tools = expected_tools(info["serverInfo"]["version"])
        self.send({"method": "notifications/initialized"})
        if roots:
            self.provide_roots(roots)
        assert {tool["name"] for tool in self.rpc("tools/list", {})["tools"]} == self.tools

    def provide_roots(self, roots):
        request = self.until(lambda msg: msg.get("method") == "roots/list")
        self.send({"id": request["id"], "result": {"roots": [
            {"uri": root.as_uri(), "name": root.name} for root in roots
        ]}})

    def call(self, repo, agent, name, **args):
        meta = {"threadId": agent, "sessionId": "A" if agent == "B" else agent, "windowId": f"{agent}:0"}
        result = self.rpc("tools/call", {"name": "olem_" + name, "arguments": {"cwd": str(repo), **args}, "_meta": meta})
        assert not result.get("isError"), result
        return result["content"][0]["text"]


def check_codex(overrides, repo, env, project_server=False):
    command = ["codex", "app-server", "--stdio"] + [part for entry in overrides for part in ("-c", entry)]
    client = compat.Client(command, repo, env)
    try:
        client.initialize()
        hooks = client.rpc("hooks/list", {"cwds": [str(repo)]})["data"][0]["hooks"]
        cfg = client.rpc("config/read", {"cwd": str(repo)})["config"]
        if project_server:
            server = cfg["mcp_servers"]["olem"]
            assert server["url"] == "http://127.0.0.1:1/mcp" and not server.get("command"), server
            assert len(hooks) == 1 and hooks[0]["command"] == "olem hook session-start --host codex", hooks
            return
        assert {h["eventName"] for h in hooks} == {"sessionStart", "preCompact"}, hooks
        assert len(hooks) == 2 and all(h["enabled"] and h["trustStatus"] == "trusted" for h in hooks), hooks
        assert "user" in cfg["hooks"]["state"]
        mode = cfg["features"]["code_mode"]
        assert mode["enabled"] and mode["direct_only_tool_namespaces"] == ["mcp__olem"], mode
        servers = client.rpc("mcpServerStatus/list", {})["data"]
        binary = cfg["mcp_servers"]["olem"]["command"]
        version = subprocess.check_output([binary, "--version"], env=env, text=True, timeout=8).split()[-1]
        assert [set(s["tools"]) for s in servers if s["name"] == "olem"] == [expected_tools(version)]
        thread = client.rpc("thread/start", {"cwd": str(repo), "ephemeral": True})["thread"]
        result = client.rpc("mcpServer/tool/call", {"threadId": thread["id"], "server": "olem",
                            "tool": "olem_explore", "arguments": {"cwd": str(repo), "read_files": ["src/a.rs:1-3"]}})
        assert not result.get("isError") and "fn first" in result["content"][0]["text"], result
        return cfg["mcp_servers"]["olem"], {h["eventName"]: h["command"] for h in hooks}
    finally:
        client.close()


def exercise(server, hooks, repo, other, env):
    def hook(agent, source):
        pre = source == "preCompact"
        body = {"cwd": str(repo), "session_id": "A" if agent == "B" else agent,
                "source": source, "hook_event_name": "PreCompact" if pre else "SessionStart"}
        if agent == "B":
            body["agent_id"] = agent
        command = hooks["preCompact" if pre else "sessionStart"]
        proc = subprocess.run(["/bin/sh", "-c", command], env=env, cwd=repo, input=json.dumps(body),
                              check=True, timeout=8, text=True, capture_output=True)
        return json.loads(proc.stdout or "{}").get("hookSpecificOutput", {}).get("additionalContext", "")

    def read(client, root, agent, hit):
        text = client.call(root, agent, "explore", read_files=["src/a.rs:1-30"])
        assert ("[Cache Hit]" in text) == hit, text[:400]
        return text

    assert "[olem L0 map]" in hook("A", "startup")
    cmd = [server["command"], *server["args"]]
    mcp = Mcp(cmd, repo, env)
    peer = Mcp(cmd, other, env)
    try:
        mcp.initialize()
        peer.initialize((repo, other))
        # 两个仓库包含同名文件，缺少 cwd 时必须要求选择仓库。
        query = {"name": "olem_explore", "arguments": {"read_files": ["src/a.rs:1-3"]}}
        ambiguous = peer.rpc("tools/call", query)
        assert ambiguous.get("isError") and "E_WORKSPACE_ROOT_REQUIRED" in ambiguous["content"][0]["text"], ambiguous
        for root, expected in [(repo, "{ 1 }"), (other, "{ 9 }")]:
            peer.send({"method": "notifications/roots/list_changed"})
            peer.provide_roots((root,))
            result = peer.rpc("tools/call", query)
            assert expected in result["content"][0]["text"], result
        assert "first" in mcp.call(repo, "A", "impact", paths=["src/a.rs"], symbols=["first"])
        assert "first" in mcp.call(repo, "A", "code_mode", code="return olem.outline(['src/a.rs'])")
        if "olem_exec" in mcp.tools:
            assert "fn first" in mcp.call(repo, "A", "exec", command=["cat", "src/a.rs"])
        for agent, name, file, value in [("A", "first", "a", 3), ("B", "second", "b", 4)]:
            target = f"pub fn {name}() -> i32 {{ 1 }}"
            replacement = f"pub fn {name}() -> i32 {{ {value} }}"
            path = f"src/{file}.rs"
            mcp.call(repo, agent, "apply", edits=[{"path": path, "target": target, "replacement": replacement}])
            assert replacement in (repo / path).read_text()
        verify = mcp.call(repo, "A", "verify", scope="full", commands=["cargo test --offline"])
        assert "PASSED" in verify, verify
        # 同一 MCP 连接切换线程时 Olem 会丢弃已读记录。用独立连接排除该行为。
        for client, agent in [(mcp, "A"), (peer, "B")]:
            assert "{ 3 }" in read(client, repo, agent, False)
            read(client, repo, agent, True)
            # 缓存命中后再次显式读取，Olem 按设计返回正文。
            read(client, repo, agent, False)
        assert "{ 9 }" in read(mcp, other, "A", False)
        hook("B", "preCompact")
        read(mcp, repo, "A", True)
        read(peer, repo, "B", False)
        read(peer, repo, "B", True)
        for agent, source in [("B", "compact"), ("A", "resume"), ("C", "compact")]:
            context = hook(agent, source)
            assert ("files=[src/b.rs" in context) == (agent == "B"), context
            assert ("files=[src/a.rs" in context) == (agent == "A"), context
        read(peer, repo, "B", False)
        assert "[olem continuity digest]" not in hook("B", "clear")
        read(peer, repo, "B", False)
        discovery = repo / ".git/olem/daemon.json"
        pid = json.loads(discovery.read_text())["pid"]
        mcp.close()
        assert "{ 3 }" in read(peer, repo, "C", False)
        assert json.loads(discovery.read_text())["pid"] == pid
    finally:
        mcp.close()
        peer.close()


def seed_old_daemon(binary, repo, env):
    client = Mcp([binary, "mcp", "--global", "--host", "codex", "--mode", "full"], repo, env)
    try:
        client.initialize()
        client.call(repo, "old", "explore", read_files=["src/a.rs:1-3"])
        discovery = json.loads((repo / ".git/olem/daemon.json").read_text())
        assert discovery["protocol_version"] == 3, discovery
        return discovery["pid"]
    finally:
        client.close()


def run(path, directory, project_server=None):
    overrides = json.loads(path.read_text())
    env = compat.isolated_environment(directory, "http://127.0.0.1:1")
    env.update(CODEX_HOME=str(path.parent), PATH=os.environ["PATH"], LANG="en_US.UTF-8",
               RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")))
    if project_server is not None:
        check_codex(overrides, project_server, env, project_server=True)
        print("Codex 保留项目的 HTTP 服务和会话钩子")
        return
    repo, other = directory / "项目 空格", directory / "other"
    project(repo, env, 1)
    project(other, env, 9)
    binary = json.loads(next(v.split("=", 1)[1] for v in overrides if v.startswith("mcp_servers.olem.command=")))
    try:
        old = os.environ.get("CODEY_TEST_OLD_OLEM")
        old_pid = seed_old_daemon(old, repo, env) if old else None
        server, hooks = check_codex(overrides, repo, env)
        if old_pid:
            current = json.loads((repo / ".git/olem/daemon.json").read_text())
            assert current["protocol_version"] >= 4 and current["pid"] != old_pid, current
            print(f"Olem 共享后台协议 3 → {current['protocol_version']}")
        assert server["command"] == binary
        exercise(server, hooks, repo, other, env)
        print("Codex 与 Olem 联调通过", "本地网关" if any(v.startswith("model_providers.") for v in overrides) else "官方直连")
    finally:
        if old:
            subprocess.run([old, "stop", "--root", repo], cwd=repo, env=env, timeout=10, capture_output=True)
        for root in (repo, other):
            subprocess.run([binary, "stop", "--root", root], cwd=root, env=env, timeout=10, capture_output=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="oy-", dir="/tmp") as work:
        run(Path(sys.argv[1]), Path(work).resolve(), Path(sys.argv[2]) if len(sys.argv) > 2 else None)

#!/usr/bin/env python3
"""将已构建的 Codey 原生插件打成安装包，不加载或执行动态库。"""
import argparse
import hashlib
import json
import ipaddress
import math
import pathlib
import platform
import re
import sys
import zipfile
from urllib.parse import urlsplit, urlunsplit

MAX_PACKAGE = 64 * 1024 * 1024
EXTENSIONS = {"macos": ".dylib", "windows": ".dll", "linux": ".so"}


def valid_version(value):
    if len(value) > 64:
        return False
    version, _, build = value.partition("+")
    core, _, pre = version.partition("-")
    parts = core.split(".")
    if len(parts) != 3 or any(not re.fullmatch(r"0|[1-9][0-9]*", p) or int(p) >= 2**64 for p in parts):
        return False
    if "+" in value and not re.fullmatch(r"[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*", build):
        return False
    return "-" not in version or all(
        re.fullmatch(r"[A-Za-z0-9-]+", part) and not re.fullmatch(r"0[0-9]+", part)
        for part in pre.split(".")
    )


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        parser.error("--config 包含重复字段")
    return fields


def finite_number(text):
    number = float(text)
    if not math.isfinite(number):
        parser.error("--config 包含非有限值或超出可表示范围的数字")
    return number


def valid_id(value):
    # Keep this rule aligned with codey_plugins::package::valid_id.
    return (len(value) <= 96 and re.fullmatch(r"[a-z][a-z0-9._-]*", value) is not None
            and ".." not in value and not value.endswith("."))


def allowed_header_name(value, response=False):
    # Lifecycle response metadata is readable, while credentials stay private.
    if not value.isascii():
        return False
    name = value.lower()
    if response and name in {"content-type", "content-length", "content-encoding", "retry-after"}:
        return True
    return (len(name) <= 128 and re.fullmatch(r"[a-z0-9!#$%&'*+.^_`|~\-]+", name) is not None
            and name not in {
                "authorization", "proxy-authorization", "cookie", "set-cookie", "host",
                "connection", "keep-alive", "proxy-connection", "te", "trailer",
                "transfer-encoding", "upgrade", "content-length", "content-type",
                "content-encoding", "accept-encoding", "chatgpt-account-id",
                "openai-organization", "openai-project", "api-key", "x-api-key",
            }
            and not name.startswith(("x-codey-", "sec-"))
            and not any(part in name for part in ("token", "credential", "authorization")))


reconfigure = getattr(sys.stderr, "reconfigure", None)
if callable(reconfigure):
    reconfigure(encoding="utf-8")

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--library", type=pathlib.Path, required=True)
parser.add_argument("--config", type=pathlib.Path, help="UTF-8 JSON 对象配置模板（最多 1 MiB，省略时使用空对象）")
parser.add_argument("--output", type=pathlib.Path, required=True)
parser.add_argument("--id", required=True)
parser.add_argument("--name", required=True)
parser.add_argument("--version", required=True)
parser.add_argument("--platform", choices=EXTENSIONS, default={"Darwin":"macos", "Windows":"windows", "Linux":"linux"}.get(platform.system()))
parser.add_argument("--arch", default=platform.machine())
parser.add_argument("--header", action="append", default=[])
parser.add_argument("--capability", action="append", default=[], choices=["request.lifecycle.v1", "request.lifecycle.auth", "request.lifecycle.api_key", "request.lifecycle.turn_state", "provider.route.v1", "provider.transport.v1", "provider.account.v1", "appserver.call.v1"])
parser.add_argument("--api-key-url", action="append", default=[], help="精确授权的 HTTPS Responses endpoint（回环测试允许 HTTP）")
parser.add_argument("--response-header", action="append", default=[])
parser.add_argument("--lifecycle-failure-policy", choices=["abort", "continue"])
parser.add_argument("--lifecycle-max-wait-ms", type=int)
args = parser.parse_args()
if args.output.suffix != ".codey-plugin":
    parser.error("输出文件必须使用 .codey-plugin 扩展名")
if not valid_id(args.id):
    parser.error("插件 ID 无效：须以小写字母开头，只含小写字母、数字及 ._-，最多 96 字符，不含连续点或末尾点")
if not args.name.strip() or len(args.name.encode("utf-8")) > 160:
    parser.error("--name 不能为空，且不能超过 160 个 UTF-8 字节")
if not valid_version(args.version):
    parser.error("--version 须为不超过 64 字符的语义化版本号，例如 1.0.0 或 1.0.0-rc.1")
machine = args.arch.lower()
args.arch = {"arm64": "aarch64", "amd64": "x86_64"}.get(machine, machine)
if not re.fullmatch(r"[a-z0-9_]+", args.arch):
    parser.error("--arch 需要 Rust 架构名，例如 aarch64 或 x86_64")
if args.platform not in EXTENSIONS or args.library.suffix != EXTENSIONS[args.platform]:
    parser.error("--platform 与 --library 扩展名不匹配，macos 用 .dylib，windows 用 .dll，linux 用 .so")
entry = "lib/" + args.library.name
if (len(entry) > 240 or not re.fullmatch(r"[A-Za-z0-9._+-]+", args.library.name)
        or re.fullmatch(r"CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9]", args.library.name.split(".")[0].upper())):
    parser.error("--library 文件名不符合宿主的安装路径规则")
capabilities = list(args.capability)
transport = "provider.transport.v1" in capabilities
if (transport and "provider.route.v1" not in capabilities) or (("provider.account.v1" in capabilities) != transport):
    parser.error("插件传输须同时声明线路、传输与账号授权能力")
if len(set(capabilities)) != len(capabilities):
    parser.error("扩展能力不能重复声明")
lifecycle = "request.lifecycle.v1" in capabilities
if not lifecycle and ("request.lifecycle.auth" in capabilities or "request.lifecycle.api_key" in capabilities or "request.lifecycle.turn_state" in capabilities or args.response_header
                      or args.lifecycle_failure_policy is not None or args.lifecycle_max_wait_ms is not None):
    parser.error("生命周期参数需要 --capability request.lifecycle.v1")
api_key = "request.lifecycle.api_key" in capabilities
if api_key != bool(args.api_key_url):
    parser.error("--api-key-url 与 --capability request.lifecycle.api_key 必须同时声明，授权列表不能为空")
if len(args.api_key_url) > 32:
    parser.error("API Key URL 最多声明 32 项")
api_key_urls = []
for value in args.api_key_url:
    try:
        parsed = urlsplit(value)
        host = parsed.hostname
        port = parsed.port
        loopback = host == "localhost"
        try:
            loopback = loopback or (host is not None and ipaddress.ip_address(host).is_loopback)
        except ValueError:
            pass
        if (not host or len(value.encode("utf-8")) > 2048 or any(c.isspace() or ord(c) < 32 or ord(c) == 127 for c in value)
                or any(c in value for c in ("*", "\\", "?", "#")) or "@" in parsed.netloc
                or not (parsed.scheme == "https" or parsed.scheme == "http" and loopback)
                or parsed.path not in ("/responses", "/responses/compact", "/v1/responses", "/v1/responses/compact")):
            raise ValueError()
        # Python's built-in IDNA codec can map a domain to a different target
        # than the host's URL parser. Require explicit ASCII/Punycode instead.
        if not host.isascii():
            parser.error("API Key URL 的域名必须使用 ASCII 或 Punycode，避免改变授权目标")
        host = host.lower()
        authority = f"[{host}]" if ":" in host else host
        if port is not None and port != (443 if parsed.scheme == "https" else 80):
            authority += f":{port}"
        normalized = urlunsplit((parsed.scheme, authority, parsed.path, "", ""))
    except (ValueError, UnicodeError):
        parser.error("API Key URL 必须是精确的 HTTPS Responses URL（回环测试允许 HTTP）")
    if normalized in api_key_urls:
        parser.error("API Key URL 不能重复")
    api_key_urls.append(normalized)
if args.lifecycle_max_wait_ms is not None and not 1 <= args.lifecycle_max_wait_ms <= 600000:
    parser.error("生命周期等待上限必须是 1–600000 毫秒")
if args.header and not lifecycle:
    parser.error("请求头参数需要 --capability request.lifecycle.v1")
for names, response in ((args.header, False), (args.response_header, True)):
    if len(names) > 32 or len({name.lower() for name in names}) != len(names):
        parser.error("请求头和响应头各最多声明 32 项，名称不能重复")
    if any(not allowed_header_name(name, response) for name in names):
        parser.error("插件声明了禁止使用或无效的请求头或响应头")
config = b"{}\n"
if args.config is not None:
    if args.config.is_symlink() or not args.config.is_file():
        parser.error("配置模板必须是普通文件，不能是符号链接")
    try:
        with args.config.open("rb") as source:
            config = source.read(1024 * 1024 + 1)
    except OSError as error:
        parser.error(f"读取 --config 失败，{error}")
if len(config) > 1024 * 1024:
    parser.error("配置模板超过 1 MiB")
try:
    # 只检查结构和数字范围，写入安装包时保留原始字节。
    value = json.loads(config.decode("utf-8"), object_pairs_hook=unique_fields,
                       parse_int=finite_number, parse_float=finite_number, parse_constant=finite_number)
    if b"\\u" in config:
        json.dumps(value, ensure_ascii=False).encode("utf-8")
except (ValueError, RecursionError):
    parser.error("配置模板必须是有效的 UTF-8 JSON")
if not isinstance(value, dict):
    parser.error("配置模板必须是 JSON 对象")
pending = [(value, "$", 1)]
while pending:
    current, path, depth = pending.pop()
    entries = enumerate(current) if isinstance(current, list) else current.items()
    for key, child in entries:
        if not isinstance(child, (dict, list)) and key != "_comments":
            continue
        if depth >= 127:
            parser.error("--config 嵌套不能超过 127 层")
        child_path = f"{path}[{json.dumps(key, ensure_ascii=False)}]"
        if key == "_comments":
            if not isinstance(child, dict):
                parser.error(f"配置注释 {child_path} 必须是对象，且每项说明必须是字符串。")
            for name, description in child.items():
                if not isinstance(description, str):
                    parser.error(f"配置注释 {child_path}[{json.dumps(name, ensure_ascii=False)}] 必须是字符串。")
        else:
            pending.append((child, child_path, depth + 1))
try:
    if not args.library.is_file():
        parser.error("--library 必须指向已构建的动态库文件")
    if args.library.stat().st_size > MAX_PACKAGE:
        parser.error("--library 超过 64 MiB")
except OSError as error:
    parser.error(f"无法读取 --library，{error}")
manifest = {
    "id": args.id, "name": args.name, "version": args.version,
    "abiVersion": 1, "platform": args.platform, "arch": args.arch,
    "entry": entry,
    "capabilities": capabilities,
    "headerNames": args.header
}
if lifecycle:
    manifest["responseHeaderNames"] = args.response_header
    if api_key:
        manifest["apiKeyUrls"] = api_key_urls
    if args.lifecycle_failure_policy is not None:
        manifest["lifecycleFailurePolicy"] = args.lifecycle_failure_policy
    if args.lifecycle_max_wait_ms is not None:
        manifest["lifecycleMaxWaitMs"] = args.lifecycle_max_wait_ms
try:
    args.output.parent.mkdir(parents=True, exist_ok=True)
    output = args.output.open("xb")
except FileExistsError:
    parser.error("--output 已存在，请更换文件名")
except OSError as error:
    parser.error(f"无法创建 --output，{error}")
try:
    with output:
        with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as package:
            # 摘要与压缩使用同一批字节，不把整份动态库装入内存。
            digest = hashlib.sha256()
            with args.library.open("rb") as source, package.open(entry, "w") as target:
                while chunk := source.read(256 * 1024):
                    if source.tell() > MAX_PACKAGE:
                        raise ValueError("--library 超过 64 MiB")
                    digest.update(chunk)
                    target.write(chunk)
            manifest["librarySha256"] = digest.hexdigest()
            package.writestr("manifest.json", json.dumps(manifest, ensure_ascii=False, indent=2))
            package.writestr("config.json", config)
        if output.tell() > MAX_PACKAGE:
            raise ValueError("安装包超过 64 MiB")
except (OSError, ValueError) as error:
    args.output.unlink(missing_ok=True)
    parser.error(f"--output 写入失败，{error}")
print(args.output)

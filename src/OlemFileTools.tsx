import { useEffect, useState } from "react";
import {
  IconAlertCircle, IconCheck, IconChevronDown, IconDownload, IconFileSearch,
  IconFolderOpen, IconPackage, IconRefresh, IconShieldCheck, IconTerminal2, IconTrash,
} from "@tabler/icons-react";
import type { LocalOlem, LocalOlemDiscovery, LocalOlemVersion, OlemStatus } from "./App.types";
import { invoke } from "./api";
import { errorText } from "./appUtils";
import { Button, Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, Switch, Tooltip } from "./components/ui";
import { OlemActions } from "./OlemActions";
import { olemSettingDetails } from "./runtimeStatusPresentation";

type Props = {
  active: boolean;
  enabled: boolean;
  savedEnabled: boolean;
  status: OlemStatus;
  local: LocalOlem | null;
  savedLocal: LocalOlem | null;
  running: boolean;
  runningLocal: LocalOlem | null;
  container: HTMLElement | null;
  busy: boolean;
  editingDisabled: boolean;
  onToggle: (enabled: boolean, source?: { localPath: string | null }) => Promise<boolean>;
  onRemove: () => void;
  onUnmanage: () => void;
  onCheck: () => void;
  onUpdate: () => void;
};

function sameLocal(a?: LocalOlem | null, b?: LocalOlem | null) {
  return a?.path === b?.path && a?.sha256 === b?.sha256;
}

function VersionStatus({ info }: { info: LocalOlemVersion }) {
  const text = !info.compatible ? "不兼容" : info.source === "verified" ? "已验证" : "版本兼容";
  const source = { binary: "程序内的版本信息", package: "安装包信息", checked: "手动检查结果", verified: "已验证版本及工具" }[info.source];
  return <span className={`olem-version-state ${info.compatible ? "compatible" : "incompatible"}`} title={source}>
    {info.compatible ? <IconCheck aria-hidden="true" /> : <IconAlertCircle aria-hidden="true" />}{text}
  </span>;
}

function InstallProgress({ status }: { status: OlemStatus }) {
  const { downloadedBytes = 0, totalBytes } = status;
  const text = totalBytes && downloadedBytes === totalBytes
    ? "正在验证 Olem 兼容性…"
    : totalBytes ? `正在下载 Olem · ${Math.floor(downloadedBytes * 100 / totalBytes)}%`
      : downloadedBytes ? "正在下载 Olem…" : "正在查找最新兼容版本…";
  return <div className="olem-download-progress" role="status">
    <span>{text}</span>
    <progress max={totalBytes} value={totalBytes ? downloadedBytes : undefined} aria-label="Olem 下载进度" />
  </div>;
}

export function OlemFileTools({ active, enabled, savedEnabled, local, savedLocal, status, running, runningLocal, container,
  busy, editingDisabled, onToggle, onRemove, onUnmanage, onCheck, onUpdate }: Props) {
  const [discovery, setDiscovery] = useState<LocalOlemDiscovery>();
  const [scan, setScan] = useState(0);
  const [scanning, setScanning] = useState(false);
  const [scanError, setScanError] = useState("");
  const [open, setOpen] = useState(false);
  const [choice, setChoice] = useState("");
  const [picked, setPicked] = useState("");
  const [error, setError] = useState("");
  const [operation, setOperation] = useState<"pick" | "verify" | "install" | null>(null);
  const [checkingPath, setCheckingPath] = useState("");
  const [checkError, setCheckError] = useState<{ path: string; message: string }>();
  const { blockedReason, description } = olemSettingDetails(status, enabled, running);
  const blocked = Boolean(blockedReason);
  const managedInUse = (running && !runningLocal) || Boolean(status.runningVersion);
  const managedSourceEnabled = (!local && enabled) || (!savedLocal && savedEnabled);
  const removeTooltip = managedInUse
    ? "当前 Codex 正在使用 Codey 管理的 Olem，请先关闭或切换来源并重启 Codex"
    : managedSourceEnabled
      ? "请先关闭或切换 Codey 管理的 Olem 并保存设置后再移除安装"
      : "移除 Codey 管理的 Olem 安装";
  const canUnmanage = status.userConfigured && status.externalOlem === true && !status.detectionFailed;
  const pending = Boolean(operation || checkingPath || status.installing || status.checking);
  const localError = local && sameLocal(local, discovery?.selected) ? discovery?.selectedError : null;
  const detected = discovery?.paths ?? [];
  const paths = [...new Set([picked, local?.path, savedLocal?.path, ...detected].filter((path): path is string => Boolean(path)))];

  useEffect(() => {
    if (!active || blocked) setOpen(false);
    // 外部配置只阻止注册。仍需只读检查已选程序，避免漏报同一路径的文件变化。
    if (!active || (blocked && !local)) return;
    let cancelled = false;
    setScanning(true);
    setScanError("");
    void invoke<LocalOlemDiscovery>("discover_local_olem", local ? { selected: local } : {}).then(
      result => { if (!cancelled) setDiscovery(result); },
      reason => { if (!cancelled) setScanError(errorText(reason)); },
    ).finally(() => { if (!cancelled) setScanning(false); });
    return () => { cancelled = true; };
  }, [active, blocked, scan, local?.path, local?.version, local?.sha256]);

  function select(path: string) {
    setChoice(path);
    setError("");
  }
  function rescan() {
    setError("");
    setCheckError(undefined);
    setScan(n => n + 1);
  }
  function showSources() {
    setCheckError(undefined);
    select(local?.path ?? "");
    setOpen(true);
  }
  function toggle(checked: boolean) {
    if (checked && (localError || (local && scanError) || (!local && !status.available && (!discovery || scanning || detected.length || scanError)))) {
      showSources();
      return;
    }
    void onToggle(checked);
  }
  async function pick() {
    setOperation("pick");
    setError("");
    try {
      const file = await invoke<string | null>("pick_local_olem");
      if (file) {
        setPicked(file);
        select(file);
        rescan();
      }
    } catch (reason) {
      setError(errorText(reason));
    } finally { setOperation(null); }
  }
  async function checkVersion(path: string) {
    setCheckingPath(path);
    setCheckError(undefined);
    setError("");
    try {
      const info = await invoke<LocalOlemVersion>("check_local_olem_version", { path });
      setDiscovery(old => old && { ...old, versions: { ...old.versions, [path]: info } });
    } catch (reason) {
      setCheckError({ path, message: errorText(reason) });
    } finally { setCheckingPath(""); }
  }
  async function confirm() {
    setOperation(choice ? "verify" : "install");
    setError("");
    try {
      if (await onToggle(true, { localPath: choice || null })) {
        // 恢复原文件后路径和校验值可能完全相同，也要清除旧警告。
        if (choice && localError) setScan(n => n + 1);
        setOpen(false);
      }
    } catch (reason) {
      setError(errorText(reason));
    } finally { setOperation(null); }
  }

  const missingChoice = Boolean(choice && !paths.includes(choice));
  const candidate = discovery?.versions[choice];
  const incompatible = candidate?.compatible === false;
  const version = local?.version ?? status.version;
  let detail = description;
  if (!blocked && (!running || enabled)) {
    if (local && (localError || scanError)) detail = "本地程序暂不可用，Codey 不会自动下载或替换它";
    else if (local && enabled && (!sameLocal(local, savedLocal) || !savedEnabled)) {
      detail = "本地 Olem 已验证，保存设置并重启 Codex 后生效";
    } else if (running && !sameLocal(local, runningLocal)) {
      detail = `当前使用${runningLocal ? "本地版本" : " Codey 管理的版本"}，重启 Codex 后切换到${local ? "本地版本" : " Codey 管理的版本"}`;
      if (local && runningLocal) detail = `当前使用本地 v${runningLocal.version}，重启 Codex 后切换到所选程序`;
    } else if (local) {
      detail = `${running ? "本次已加载" : enabled ? "重启 Codex 后加载" : "已选择"}本地 Olem，更新由原安装渠道负责`;
    } else if (running && status.runningVersion && status.available && status.runningVersion !== status.version) {
      detail = `当前运行 v${status.runningVersion}，重启 Codex 后使用 v${status.version}`;
    } else if (!enabled && detected.length) {
      const found = discovery?.versions[detected[0]];
      detail = detected.length > 1 ? `检测到 ${detected.length} 个本地 Olem，可在来源中选择`
        : found ? `检测到本地 Olem v${found.version}，${found.compatible ? "版本兼容，可直接复用" : "版本不兼容，可使用 Codey 管理的版本"}`
          : "检测到本地 Olem，可在来源中检查版本";
    }
  }
  const switchingToManaged = !local && Boolean(savedLocal);
  if (!blocked && switchingToManaged && status.available) {
    detail = enabled
      ? "保存更改后可检查和安装更新，重启 Codex 后切换到 Codey 管理的版本"
      : "保存更改后可检查和安装更新，Olem 将保持关闭";
  }
  const toggleControl = <Switch checked={enabled} disabled={editingDisabled || pending || (blocked && !enabled)}
    onCheckedChange={toggle} aria-label="启用 Olem 文件工具" />;
  const action = choice ? (enabled ? "验证并使用" : "验证并启用")
    : !status.available ? (enabled ? "下载并使用" : "下载并启用") : (enabled ? "切换到 Codey 管理" : "启用");

  return (
    <div className={`feature-card ${enabled && !blocked && !localError ? "active" : ""}`}>
      <span className="feature-card-icon" aria-hidden="true"><IconFileSearch size={15} /></span>
      <div className="feature-card-header olem-header">
        <div className="feature-card-title">
          <strong>Olem 文件工具</strong>
          {!blocked && <Button size="xs" variant="secondary" className="olem-source-button" aria-label="选择 Olem 来源"
            aria-haspopup="dialog" disabled={busy || pending} onClick={showSources}>
            {local ? "本地" : "Codey 管理"}
            {version && <span className="font-mono">v{version}</span>}
            <IconChevronDown aria-hidden="true" />
          </Button>}
          <OlemActions popupContainer={container} />
          {!blocked && !local && status.available && !status.installing && (
            <Button size="xs" variant="ghost" disabled={busy || Boolean(operation) || switchingToManaged} isPending={status.checking} onClick={onCheck}>
              <IconRefresh aria-hidden="true" className={status.checking ? "animate-spin" : undefined} />
              {status.checking ? "正在检查…" : "检查更新"}
            </Button>
          )}
          {!blocked && !local && !pending && status.available && status.latestVersion && (
            <Button size="xs" variant="secondary" disabled={busy || switchingToManaged} onClick={onUpdate}>
              <IconDownload aria-hidden="true" />更新至 v{status.latestVersion}
            </Button>
          )}
          {!blocked && status.available && (
            <Tooltip
              content={removeTooltip}
              position="top"
            >
              <span>
                <Button
                  size="xs"
                  variant="ghost"
                  disabled={busy || pending || managedSourceEnabled || managedInUse}
                  onClick={onRemove}
                >
                  <IconTrash aria-hidden="true" />移除安装
                </Button>
              </span>
            </Tooltip>
          )}
        </div>
        {blocked ? <Tooltip content={blockedReason} position="top">
          <span className="olem-disabled-switch-tooltip" tabIndex={0} aria-label={blockedReason}>{toggleControl}</span>
        </Tooltip> : toggleControl}
      </div>
      <div className="feature-card-body olem-management">
        {status.installing ? <InstallProgress status={status} /> : <small>{detail}</small>}
        {local && (localError || scanError) && <div className="olem-install-error">
          <span role="alert">{scanError || localError}</span>
          {!blocked && <Button variant="secondary" size="xs" disabled={busy || pending} onClick={showSources}>重新验证</Button>}
        </div>}
        {canUnmanage && <>
          {localError && <small>如需由 Codey 加载，请先取消外部纳管，再验证本地程序。</small>}
          <Button size="xs" variant="secondary" disabled={busy || pending} onClick={onUnmanage}>
            取消外部纳管
          </Button>
        </>}
        {!blocked && !local && !pending && (status.installError || (!status.available && enabled)) && (
          <div className="olem-install-error">
            {status.installError && <span role="alert">{status.installError}</span>}
            {!status.available && <Button size="xs" variant="secondary" disabled={busy} onClick={() => toggle(true)}>
              {enabled ? "重新安装" : "重试并启用"}
            </Button>}
          </div>
        )}
      </div>
      <Dialog open={open && !blocked} onOpenChange={next => { if (!operation && !checkingPath) setOpen(next); }}>
        <DialogContent container={container} className="olem-source-dialog sm:w-[528px]">
          <DialogHeader className="olem-source-header">
            <DialogTitle>选择 Olem 来源</DialogTitle>
            <DialogDescription>保存设置并重启 Codex 后生效</DialogDescription>
          </DialogHeader>
          <div className="olem-sources" role="radiogroup" aria-label="Olem 来源">
            <label className="olem-choice olem-managed-choice">
              <input type="radio" name="olem-source" checked={!choice} disabled={pending} onChange={() => select("")} />
              <span className="olem-source-icon"><IconPackage aria-hidden="true" /></span>
              <span className="olem-source-info">
                <span className="olem-source-name"><strong>Codey 管理</strong>
                  {status.version && <span className="olem-source-version">v{status.version}</span>}
                </span>
                <span className="olem-source-detail">{status.available ? "独立安装，可在 Codey 中检查更新" : "首次启用时下载最新兼容版本"}</span>
              </span>
              <span className="olem-choice-indicator"><IconCheck aria-hidden="true" /></span>
            </label>
            <div className="olem-source-heading">
              <strong>本地程序</strong>
              <Button size="xs" variant="ghost" loading={scanning} disabled={pending} onClick={rescan}>
                {!scanning && <IconRefresh aria-hidden="true" />}重新检测
              </Button>
              <Button size="xs" variant="ghost" loading={operation === "pick"} disabled={pending} onClick={pick}>
                {operation !== "pick" && <IconFolderOpen aria-hidden="true" />}选择文件
              </Button>
            </div>
            <div className="olem-candidates" aria-busy={scanning}>
              {paths.map(path => {
                const info = discovery?.versions[path];
                const origin = path === picked ? "手动选择" : path === savedLocal?.path && !localError ? "已保存" : "自动检测";
                const checking = path === checkingPath;
                const canCheck = !info || !info.compatible || info.source === "package";
                return <div key={path} className="olem-candidate">
                  <div className="olem-choice">
                    <label className="olem-local-choice">
                      <input type="radio" name="olem-source" checked={choice === path} disabled={pending} onChange={() => select(path)} />
                      <span className="olem-source-icon"><IconTerminal2 aria-hidden="true" /></span>
                      <span className="olem-source-info">
                        <span className="olem-source-name">
                          <strong>{origin}</strong>
                          {info ? <>
                            <span className="olem-source-version">v{info.version}</span>
                            <VersionStatus info={info} />
                          </> : <span className="olem-version-unknown">{scanning ? "检测中…" : "版本未知"}</span>}
                        </span>
                        <span className="olem-source-detail olem-source-path" title={path} dir="ltr">{path}</span>
                      </span>
                      <span className="olem-choice-indicator"><IconCheck aria-hidden="true" /></span>
                    </label>
                    {canCheck && <Button className="olem-check-version" variant="link" size="xs" disabled={pending || scanning}
                      aria-description={path}
                      loading={checking} onClick={() => void checkVersion(path)}>
                      {checking ? "检查中…" : "检查版本"}
                    </Button>}
                  </div>
                  {checkError?.path === path && <p className="olem-source-error" role="alert">{checkError.message}</p>}
                </div>;
              })}
              {!paths.length && !scanError && <p className="olem-source-empty" role="status">
                <IconTerminal2 aria-hidden="true" />{scanning ? "正在检测本地程序…" : "未检测到本地 Olem，可手动选择文件"}
              </p>}
            </div>
            {incompatible && discovery && <p className="olem-source-error" role="alert">
              请选择 v{discovery.minimum} 及以上、低于 v{discovery.before} 的正式版。
            </p>}
            {(error || scanError || (choice === local?.path && localError) || (!choice && status.installError)) &&
              <p className="olem-source-error" role="alert">{error || scanError || (choice === local?.path && localError) || status.installError}</p>}
            {missingChoice && <p className="olem-source-error" role="alert">已选程序不在检测结果中，请重新选择来源。</p>}
            {operation === "install" && <InstallProgress status={status} />}
          </div>
          <div className="olem-source-footer">
            <div className="olem-source-tip"><IconShieldCheck aria-hidden="true" />
              <span>仅检查版本或启用时运行本地程序。请选择可信文件，由原渠道更新。</span>
            </div>
            <div className="olem-source-buttons">
              <Button size="sm" variant="secondary" disabled={Boolean(operation || checkingPath)} onClick={() => setOpen(false)}>取消</Button>
              <Button size="sm" variant="default" isPending={operation === "verify" || operation === "install"}
                disabled={pending || busy || missingChoice || incompatible || (!!choice && scanning) || (!choice && !local && enabled && status.available)} onClick={confirm}>
                {operation === "verify" ? "正在验证…" : operation === "install" ? "正在安装…" : action}
              </Button>
            </div>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}

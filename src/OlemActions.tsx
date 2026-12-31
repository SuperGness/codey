import { useState } from "react";
import { toast } from "@heroui/react";
import { IconAlertTriangle, IconBrandGithub, IconChartBar, IconChevronDown, IconRefresh } from "@tabler/icons-react";
import { invoke } from "./api";
import { errorText } from "./appUtils";
import {
  Button, Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, Tooltip,
} from "./components/ui";
import { formatBytes } from "./formatters";
import {
  bytesPerToken, countOlemCalls, emptyOlemGainReason, estimateOlemGain, olemCallTypes, type OlemGain, usdPerMillionTokens,
} from "./olemGain";

const counts = new Intl.NumberFormat("zh-CN");

function GainSummary({ gain }: { gain: OlemGain }) {
  const { reads, logs, total, cost } = estimateOlemGain(gain);
  return (
    <div className="olem-summary">
      <dl className="olem-metrics">
        <div>
          <dt>预计节省 Token</dt>
          <dd>{counts.format(total)}</dd>
        </div>
        <div>
          <dt>预计节省费用</dt>
          <dd>{cost}</dd>
        </div>
      </dl>
      <div className="olem-meter" aria-hidden="true">
        <span className="olem-read" style={{ flexGrow: reads }} />
        <span className="olem-log" style={{ flexGrow: logs }} />
      </div>
      <dl className="olem-breakdown">
        <div>
          <dt><i className="olem-read" />避免重复读取</dt>
          <dd>{counts.format(reads)} Token</dd>
        </div>
        <div>
          <dt><i className="olem-log" />折叠日志</dt>
          <dd>{counts.format(logs)} Token</dd>
        </div>
      </dl>
      <p className="olem-note">
        共减少 {formatBytes(gain.duplicateReadSavedBytes + gain.logSavedBytes)} 文本。按每 {bytesPerToken} 字节约 1 个 Token、每百万输入 Token {usdPerMillionTokens} 美元估算，实际费用以账单为准。
      </p>
    </div>
  );
}

function GainWarning({ children }: { children: string }) {
  return (
    <p className="olem-warning">
      <IconAlertTriangle size={16} aria-hidden="true" />
      {children}
    </p>
  );
}

function ToolCallSummary({ gain }: { gain: OlemGain }) {
  const calls = gain.toolCalls;
  if (!calls) {
    return (
      <div className="olem-calls olem-calls-unavailable">
        <strong>预计替代原生工具次数暂不可用</strong>
        <p className="olem-note">{gain.toolCallError || "未找到 Codex 本地调用索引。收益记录只覆盖部分操作，无法据此推算总次数。"}</p>
      </div>
    );
  }
  const total = countOlemCalls(calls);
  const rankedTypes = [...olemCallTypes].sort(([a], [b]) => calls[b] - calls[a]);
  return (
    <details className="olem-calls">
      <summary>
        <IconChartBar size={17} aria-hidden="true" />
        <span>预计替代原生工具</span>
        <strong>{counts.format(total)} 次</strong>
        <IconChevronDown size={16} aria-hidden="true" />
      </summary>
      <dl className="olem-call-types">
        {rankedTypes.map(([key, label]) => {
          const share = total ? calls[key] / total * 100 : 0;
          const percentage = share > 0 && share < 0.1 ? "<0.1%" : `${share.toFixed(1)}%`;
          return (
            <div key={key}>
              <dt>{label}</dt>
              <dd>
                <span className="olem-call-track" aria-hidden="true">
                  <span style={{ width: `${share}%` }} />
                </span>
                <span>{counts.format(calls[key])} 次</span>
                <span className="olem-call-share">{total ? percentage : "—"}</span>
              </dd>
            </div>
          );
        })}
      </dl>
      <p className="olem-note">
        每次已完成的 Olem 调用按替代 1 次估算。仅统计 Codex 本地索引中匹配到已信任项目的调用，按调用 ID 去重。
      </p>
    </details>
  );
}

export function OlemActions({ popupContainer }: { popupContainer: HTMLElement | null }) {
  const [open, setOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const [gain, setGain] = useState<OlemGain | null>(null);
  const [error, setError] = useState("");

  async function loadGain() {
    if (loading) return;
    setLoading(true);
    setError("");
    try {
      setGain(await invoke<OlemGain>("query_olem_gain"));
    } catch (reason) {
      setGain(null);
      setError(errorText(reason));
    } finally {
      setLoading(false);
    }
  }

  const hasSavings = Boolean(gain?.eventCount);
  const failed = error || (gain?.incomplete && !hasSavings && "未能读取 Olem 收益记录，请稍后重试。");
  return (
    <>
      <span className="olem-actions">
        <Tooltip content="打开 Olem GitHub 仓库" position="top">
          <Button
            variant="ghost" size="icon-sm" aria-label="打开 Olem GitHub 仓库"
            onClick={() => void invoke("open_olem_repository").catch(reason => toast.warning(errorText(reason)))}
          >
            <IconBrandGithub aria-hidden="true" />
          </Button>
        </Tooltip>
        <Button
          variant="link" size="xs" aria-haspopup="dialog"
          onClick={() => { setOpen(true); void loadGain(); }}
        >
          <IconChartBar aria-hidden="true" />收益总览
        </Button>
      </span>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent container={popupContainer} className="olem-gain-dialog">
          <DialogHeader>
            <DialogTitle>Olem 收益总览</DialogTitle>
            <DialogDescription>汇总 Codex 已信任项目中保留的本地记录。</DialogDescription>
          </DialogHeader>
          <div className="olem-gain-body" aria-live="polite" aria-busy={loading}>
            {failed ? (
              <p role="alert">{failed}</p>
            ) : gain && hasSavings ? (
              <>
                <GainSummary gain={gain} />
                {gain.incomplete && <GainWarning>部分记录无法读取，未计入总览。</GainWarning>}
              </>
            ) : (
              <p className="olem-empty">{gain ? emptyOlemGainReason(gain) : "正在读取本地记录…"}</p>
            )}
            {gain && !gain.noTrustedProjects && <ToolCallSummary gain={gain} />}
            {gain?.toolCalls && gain.toolCallError && <GainWarning>{gain.toolCallError}</GainWarning>}
            {gain?.toolCalls && !gain.toolCallError && hasSavings && countOlemCalls(gain.toolCalls) === 0 && (
              <p className="olem-note">本地索引中没有匹配到已完成的调用。清理会话或更换 Codex 数据目录后，项目收益记录仍可能保留。</p>
            )}
          </div>
          <div className="olem-gain-footer">
            {gain && hasSavings && <span>{counts.format(gain.projectCount)} 个项目 · {counts.format(gain.eventCount)} 条收益记录</span>}
            <Button size="xs" variant="secondary" isPending={loading} onClick={loadGain}>
              <IconRefresh aria-hidden="true" className={loading ? "animate-spin" : undefined} />
              {failed ? "重试" : "刷新"}
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}

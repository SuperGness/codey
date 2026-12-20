import { memo, useCallback, useEffect, useRef, useState } from "react";
import { IconAlertCircle, IconBrandOpenai, IconClipboard, IconClock, IconDownload, IconFolderOpen, IconLoader2, IconLogin2 as IconLogin, IconPlus, IconRefresh, IconSparkles, IconTrash, IconUserCheck } from "@tabler/icons-react";

import { invoke } from "./api";
import { errorText } from "./appUtils";
import { useOfficialAccounts } from "./useOfficialAccounts";
import { useOfficialAccountLoginPoll } from "./useOfficialAccountLoginPoll";
import { Badge, Button, Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, TextArea, Tooltip } from "./components/ui";
import { downloadResource } from "./features/codex-extensions/download";
import { maskEmail } from "./sensitiveText";
import type { Confirmation, OfficialAccount, OfficialAccountsResult } from "./App.types";

type Subscription = { subscriptionExpiresAt: number | null; error?: string };
type SubscriptionCacheEntry = { key: string; until: number; result: Subscription };

type AccountUsageSnapshot = {
  status: string; message?: string; reason?: string; fetchedAt?: number; stale?: boolean;
  // 官方额度接口随额度一起返回的当前套餐，比账号记录里添加账号时的快照新。
  planType?: string;
  authGeneration?: number;
  subscription?: Subscription | "loading";
  primary?: { usedPercent: number; windowMinutes: number; resetsAt?: number } | null;
  secondary?: { usedPercent: number; windowMinutes: number; resetsAt?: number } | null;
  // 可手动重置额度的次数；expiresAt 为各次未过期的过期时间，明细不可用时为空。
  resetCredits?: ResetCredits | null;
};

type ResetCredits = { availableCount: number; nextExpiresAt?: number; expiresAt?: number[] };

type LoginStart = { loginId: string; authUrl: string; browserOpened?: boolean };
type OfficialAccountCredentialExport = {
  status?: string;
  fileName: string;
  content: string;
};

// 账号较多时连续额度查询容易触发官方风控，逐条读取之间留出间隔。
const USAGE_QUERY_STAGGER_MS = 200;
const SUBSCRIPTION_CACHE_MS = 15 * 60_000;
const SUBSCRIPTION_RETRY_MS = 60_000;
// 与页头一致：最近一次重置在 18 小时内过期时提示。
const RESET_CREDIT_EXPIRING_MS = 18 * 60 * 60_000;
const MANUAL_CREDENTIAL_MAX_BYTES = 64 * 1024;

function createUsageSession() {
  return {
    cancelled: false,
    subscriptionQueue: Promise.resolve(),
    requests: new Map<string, number>(),
  };
}

function normalizePlan(plan?: string) {
  const value = plan?.trim().toLowerCase() || "";
  const compact = value.replace(/[\s_$-]/g, "");
  if (compact === "pro100") return "prolite";
  if (compact === "pro200") return "pro";
  if (compact === "pro500") return "promax";
  return value;
}

function isProPlan(plan?: string) {
  const p = normalizePlan(plan);
  return p === "prolite" || p === "pro" || p === "promax";
}

function formatPlan(plan?: string) {
  const known: Record<string, string> = { free: "Free", plus: "Plus", prolite: "Pro 100", pro: "Pro 200", promax: "Pro 500", team: "Team", business: "Business", enterprise: "Enterprise", edu: "Edu" };
  const label = known[normalizePlan(plan)];
  return typeof label === "string" ? label : plan?.trim() || "";
}

function planTagClass(plan?: string) {
  const p = normalizePlan(plan);
  if (p === "plus") return "official-account-plan-badge is-plus";
  if (p === "prolite") return "official-account-plan-badge is-pro is-pro-100";
  if (p === "pro") return "official-account-plan-badge is-pro is-pro-200";
  if (p === "promax") return "official-account-plan-badge is-pro is-pro-500";
  if (p === "team" || p === "business" || p === "enterprise") return "official-account-plan-badge is-team";
  return "official-account-plan-badge is-default";
}

function formatSubscriptionExpiry(subscription: Subscription | "loading") {
  if (subscription === "loading") return "正在查询到期时间…";
  if (subscription.error) return "到期时间查询失败";
  if (subscription.subscriptionExpiresAt === null) return "官方未提供到期时间";
  const date = new Date(subscription.subscriptionExpiresAt * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  const day = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  return `套餐到期 ${day} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function formatSpecificResetTime(resetsAt?: number): { full: string; short: string; exact: string; relative: string } | null {
  if (!resetsAt) return null;
  const date = new Date(resetsAt * 1000);
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}`;

  const remaining = resetsAt * 1000 - Date.now();
  let relative = "";
  if (remaining <= 0) {
    relative = "即将重置";
  } else {
    const hours = Math.floor(remaining / 3_600_000);
    if (hours >= 48) {
      relative = `${Math.floor(hours / 24)} 天后`;
    } else if (hours >= 1) {
      relative = `${hours} 小时后`;
    } else {
      relative = `${Math.max(1, Math.floor(remaining / 60_000))} 分钟后`;
    }
  }

  const isToday =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();

  const tomorrow = new Date(now);
  tomorrow.setDate(tomorrow.getDate() + 1);
  const isTomorrow =
    date.getFullYear() === tomorrow.getFullYear() &&
    date.getMonth() === tomorrow.getMonth() &&
    date.getDate() === tomorrow.getDate();

  let dateLabel = "";
  if (isToday) {
    dateLabel = "今天 ";
  } else if (isTomorrow) {
    dateLabel = "明天 ";
  } else if (date.getFullYear() === now.getFullYear()) {
    dateLabel = `${date.getMonth() + 1}月${date.getDate()}日 `;
  } else {
    dateLabel = `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()} `;
  }

  const exact = `${dateLabel}${time}`;
  return {
    exact,
    relative,
    short: `${exact} 重置`,
    full: `${exact} 重置${relative ? `（${relative}）` : ""}`,
  };
}

function windowLabel(minutes: number) {
  if (minutes === 300) return "5 小时";
  if (minutes === 10080) return "每周";
  if (minutes % 1440 === 0) return `${minutes / 1440} 天`;
  if (minutes % 60 === 0) return `${minutes / 60} 小时`;
  return `${minutes} 分钟`;
}

// 失效账号不再查询额度：卡片直接显示本地失效原因，重新添加账号后才恢复查询。
function invalidUsageSnapshot(account: OfficialAccount): AccountUsageSnapshot {
  return {
    status: "error",
    reason: "official_account_invalid",
    message: account.invalidReason || "账号已失效，不再查询额度；重新添加该账号即可恢复",
  };
}

type UsageWindow = NonNullable<AccountUsageSnapshot["primary"]>;

// 两个窗口时短时窗口在左栏、长周期在右栏，多个账号上下对齐；只有一个窗口时
// 横跨两栏，右对齐的剩余比例与重置时刻仍和其他账号的长周期栏对齐。
function usageWindows(snapshot: AccountUsageSnapshot): UsageWindow[] {
  return [snapshot.primary, snapshot.secondary]
    .filter((window): window is UsageWindow => Boolean(window))
    .sort((left, right) => left.windowMinutes - right.windowMinutes);
}

function hasResetCredits(snapshot: AccountUsageSnapshot | null | undefined): snapshot is AccountUsageSnapshot & { resetCredits: ResetCredits } {
  return snapshot?.status === "ok" && Number.isFinite(snapshot.resetCredits?.availableCount);
}

// 官方只返回剩余次数，固定格数仅用于展示，不代表账号上限。
const RESET_CREDIT_PIPS = 8;

function ResetCreditsCell({ credits }: { credits: ResetCredits }) {
  const count = Math.max(0, Math.round(credits.availableCount));
  const head = (
    <div className="official-account-meter-head" tabIndex={count > 0 ? 0 : undefined}>
      <span className="official-account-meter-label">重置次数</span>
      <span className="official-account-meter-value">{count}<small className="is-suffix">次</small></span>
    </div>
  );
  const now = Date.now();
  const expiries = (credits.expiresAt?.length ? credits.expiresAt : credits.nextExpiresAt ? [credits.nextExpiresAt] : [])
    .filter((expiresAt) => expiresAt * 1000 > now)
    .sort((left, right) => left - right);
  const isExpiring = (expiresAt: number | undefined) =>
    expiresAt !== undefined && expiresAt * 1000 - now <= RESET_CREDIT_EXPIRING_MS;
  const pips = (
    <div className="official-account-credit-pips">
      {Array.from({ length: RESET_CREDIT_PIPS }, (_, index) => {
        if (index >= count) return <span key={index} className="is-empty" aria-hidden="true" />;
        const info = formatSpecificResetTime(expiries[index]);
        const expiry = info ? `${info.exact} 过期（${info.relative}）` : "官方暂未提供过期时间";
        return (
          <Tooltip key={index} content={expiry} asChild delay={100}>
            <span
              tabIndex={0}
              role="img"
              aria-label={`第 ${index + 1} 次重置，${expiry}`}
              className={isExpiring(expiries[index]) ? "is-expiring" : undefined}
            />
          </Tooltip>
        );
      })}
    </div>
  );
  if (count === 0) {
    return (
      <div className="official-account-meter official-account-credits is-empty">
        {head}
        {pips}
        <div className="official-account-meter-foot"><span className="official-account-meter-time">暂无可用</span></div>
      </div>
    );
  }
  const nextInfo = formatSpecificResetTime(expiries[0]);
  const unknown = Math.max(0, count - expiries.length);
  const tip = (
    <div className="official-account-credits-tip">
      <strong>可手动重置 {count} 次</strong>
      {expiries.length > 0 && (
        <ul>
          {expiries.map((expiresAt, index) => {
            const info = formatSpecificResetTime(expiresAt);
            return (
              <li key={`${expiresAt}-${index}`} className={isExpiring(expiresAt) ? "is-expiring" : undefined}>
                <span>{info?.exact}</span>
                <span>{info?.relative}过期</span>
              </li>
            );
          })}
        </ul>
      )}
      {unknown > 0 && <small>{expiries.length > 0 ? `另有 ${unknown} 次` : "官方暂未提供"}过期时间</small>}
    </div>
  );
  return (
    <div className={`official-account-meter official-account-credits${isExpiring(expiries[0]) ? " is-expiring" : ""}`}>
      <Tooltip content={tip} asChild delay={150}>
        {head}
      </Tooltip>
      {pips}
      <div className="official-account-meter-foot">
        <span className="official-account-meter-time">{nextInfo ? `最近 ${nextInfo.relative}过期` : "过期时间未知"}</span>
      </div>
    </div>
  );
}

function UsageMeter({ window, wide = false }: { window: UsageWindow; wide?: boolean }) {
  const usedPercent = Math.round(window.usedPercent);
  const remainingPercent = Math.max(0, Math.min(100, 100 - usedPercent));
  const resetInfo = formatSpecificResetTime(window.resetsAt);
  const label = windowLabel(window.windowMinutes);
  const toneClass = remainingPercent <= 10 ? "is-danger" : remainingPercent <= 30 ? "is-warning" : "is-normal";
  const title = window.resetsAt
    ? `重置时间：${new Date(window.resetsAt * 1000).toLocaleString("zh-CN")}（已消耗 ${usedPercent}%，剩余 ${remainingPercent}%）`
    : `已消耗 ${usedPercent}%，剩余 ${remainingPercent}%`;
  const resetLabel = resetInfo
    ? resetInfo.relative
      ? resetInfo.relative.endsWith("重置") ? resetInfo.relative : `${resetInfo.relative}重置`
      : resetInfo.short
    : null;
  return (
    <div className={`official-account-meter ${toneClass}${wide ? " is-wide" : ""}`} title={title}>
      <div className="official-account-meter-head">
        <span className="official-account-meter-label">{label}</span>
        <span className="official-account-meter-value">
          <small>剩余</small>
          {remainingPercent}%
        </span>
      </div>
      <div
        className="official-account-meter-track"
        role="meter"
        aria-label={`${label}剩余额度`}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={remainingPercent}
      >
        <div className="official-account-meter-fill" style={{ width: `${remainingPercent}%` }} />
      </div>
      <div className="official-account-meter-foot">
        {resetLabel ? (
          <>
            <span className="official-account-meter-reset">
              <IconClock size={11} aria-hidden="true" />
              <span>{resetLabel}</span>
            </span>
            {resetInfo?.relative && <span className="official-account-meter-time">{resetInfo.exact}</span>}
          </>
        ) : (
          <span className="official-account-meter-time">暂无重置信息</span>
        )}
      </div>
    </div>
  );
}

function UsageLine({
  snapshot,
  onRetry,
}: {
  snapshot: AccountUsageSnapshot | null;
  onRetry?: () => void;
}) {
  if (!snapshot) {
    return (
      <>
        <span className="sr-only" role="status">正在读取额度…</span>
        {[0, 1].map((index) => (
          <div key={index} className="official-account-meter is-skeleton" aria-hidden="true">
            <span className="official-account-skeleton-line" />
            <div className="official-account-meter-track" />
            <span className="official-account-skeleton-line is-short" />
          </div>
        ))}
      </>
    );
  }
  if (snapshot.status !== "ok") {
    return (
      <small className="official-account-usage is-muted">
        <IconAlertCircle size={12} className="official-account-usage-error-icon" aria-hidden="true" />
        <span>{snapshot.message || "额度暂不可用"}</span>
        {onRetry ? (
          <button
            type="button"
            className="official-account-usage-action"
            onClick={(event) => {
              event.stopPropagation();
              onRetry();
            }}
          >
            重试
          </button>
        ) : null}
      </small>
    );
  }
  const windows = usageWindows(snapshot);
  const credits = hasResetCredits(snapshot) ? <ResetCreditsCell credits={snapshot.resetCredits} /> : null;
  if (windows.length === 0) {
    return (
      <>
        <small className="official-account-usage is-muted is-span-windows">官方未返回额度窗口</small>
        {credits}
      </>
    );
  }
  return (
    <>
      {windows.map((window, index) => (
        <UsageMeter key={`${window.windowMinutes}-${index}`} window={window} wide={windows.length === 1} />
      ))}
      {credits}
      {snapshot.stale ? <span className="official-account-usage-stale">额度刷新失败，显示上次成功数据</span> : null}
    </>
  );
}

export type OfficialAccountsPanelProps = {
  officialAccountAvailable: boolean;
  isBusy: boolean;
  /** 「线路与模型」菜单是否打开；关闭时不再获取官方额度与套餐数据。 */
  active: boolean;
  maskSensitive?: boolean;
  popupContainer: HTMLElement | null;
  onAccountsLoaded?: (accounts: OfficialAccount[] | null) => void;
  onAccountsChanged: (result: OfficialAccountsResult) => void;
  onNotice: (notice: { tone: "success" | "info" | "error"; text: string }) => void;
  onRequestConfirmation?: (confirmation: Confirmation) => void;
};

function OfficialAccountsPanelComponent({
  officialAccountAvailable,
  isBusy,
  active,
  maskSensitive = false,
  popupContainer,
  onAccountsLoaded,
  onAccountsChanged,
  onNotice,
  onRequestConfirmation,
}: OfficialAccountsPanelProps) {
  const { accounts, loadError, applyResult, refresh, refreshRoutes } = useOfficialAccounts({
    onAccountsLoaded,
    onAccountsChanged,
  });
  const [pending, setPending] = useState<string | null>(null);
  const [confirmAccount, setConfirmAccount] = useState<OfficialAccount | null>(null);
  const [usages, setUsages] = useState<Record<string, AccountUsageSnapshot | null>>({});
  const [usagePending, setUsagePending] = useState<Record<string, boolean>>({});
  const usageSession = useRef(createUsageSession());
  const subscriptions = useRef(new Map<string, SubscriptionCacheEntry>());
  const [login, setLogin] = useState<LoginStart | null>(null);
  const [loginError, setLoginError] = useState("");
  const [copied, setCopied] = useState(false);
  const [manualOpen, setManualOpen] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [manualError, setManualError] = useState("");
  const [manualFileReading, setManualFileReading] = useState(false);
  const [manualFileName, setManualFileName] = useState("");
  // SIWC 二次授权与添加账号的登录共用轮询形态，但作用于既有账号。
  const [siwcLogin, setSiwcLogin] = useState<(LoginStart & { accountId: string }) | null>(null);
  const [siwcError, setSiwcError] = useState("");
  const [siwcCopied, setSiwcCopied] = useState(false);
  const [confirmSiwcAccount, setConfirmSiwcAccount] = useState<OfficialAccount | null>(null);
  const [confirmDefaultAccount, setConfirmDefaultAccount] = useState<OfficialAccount | null>(null);
  const loginRef = useRef<LoginStart | null>(null);
  loginRef.current = login;
  const siwcLoginRef = useRef<(LoginStart & { accountId: string }) | null>(null);
  siwcLoginRef.current = siwcLogin;
  const manualFileInputRef = useRef<HTMLInputElement | null>(null);
  const manualFileReadSequenceRef = useRef(0);

  const accountsRef = useRef<OfficialAccount[]>([]);
  accountsRef.current = accounts ?? [];

  const refreshUsage = useCallback(async (accountId: string, force: boolean) => {
    const session = usageSession.current;
    const previous = session.requests.get(accountId) ?? 0;
    if (session.cancelled || (!force && previous > 0)) return;
    // 手动刷新取代同一账号尚未开始的自动查询，旧结果也不能写回缓存。
    const request = previous + 1;
    session.requests.set(accountId, request);
    const isCurrent = () => !session.cancelled && session.requests.get(accountId) === request;
    const setLoading = (loading: boolean) => {
      if (isCurrent()) setUsagePending((current) => ({ ...current, [accountId]: loading }));
    };
    setLoading(true);
    setUsages((current) => ({ ...current, [accountId]: current[accountId] ?? null }));
    try {
      const usage = await invoke<AccountUsageSnapshot>("query_official_account_usage", {
        accountId,
        forceRefresh: force,
      });
      if (!isCurrent()) return;
      const known = accountsRef.current.find((account) => account.id === accountId);
      const plan = normalizePlan(usage.planType || known?.planType);
      const canQuery = known && !known.invalid && !usage.reason && plan !== "free";
      const key = `${known?.addedAt}:${usage.authGeneration}:${plan}`;
      const cached = subscriptions.current.get(accountId);
      const snapshot = { ...usage };
      // 手动刷新可跳过成功缓存，失败后仍需等待短暂的重试间隔。
      if (canQuery && cached?.key === key && cached.until > Date.now() && (!force || cached.result.error)) {
        snapshot.subscription = cached.result;
      } else {
        subscriptions.current.delete(accountId);
        if (canQuery && (force || (usage.status === "ok" && !usage.stale))) {
          snapshot.subscription = "loading";
        }
      }
      setUsages((current) => ({ ...current, [accountId]: snapshot }));
      // 后端确认账号失效后重算线路：卡片随即标红、隐藏切换默认入口，失效
      // 账号的线路同时从列表里移除。只在状态发生变化时重算一次，已标记失效的
      // 账号再次返回失效原因不会重复触发。
      const becameInvalid =
        snapshot.reason === "official_account_invalid" && !known?.invalid;
      const recovered = Boolean(known?.invalid) && snapshot.status === "ok";
      if (becameInvalid || recovered) {
        void refreshRoutes();
      }
      if (snapshot.subscription !== "loading") return;

      // 等待其他账号的订阅时仍可手动刷新，只在当前账号实际查询时禁用按钮。
      const querySubscription = async () => {
        if (!isCurrent()) return;
        if (!force) setLoading(true);
        let result: Subscription;
        try {
          result = await invoke<Subscription>("query_official_account_subscription", { accountId });
        } catch (error) {
          result = { subscriptionExpiresAt: null, error: errorText(error) };
        }
        if (!isCurrent()) return;
        if (!force) setLoading(false);
        const expiresAt = result.subscriptionExpiresAt;
        const until = Date.now() + (result.error ? SUBSCRIPTION_RETRY_MS : SUBSCRIPTION_CACHE_MS);
        subscriptions.current.set(accountId, {
          key, result, until: expiresAt === null ? until : Math.min(until, expiresAt * 1000),
        });
        setUsages((current) => ({ ...current, [accountId]: { ...snapshot, subscription: result } }));
      };
      if (force) await querySubscription();
      else session.subscriptionQueue = session.subscriptionQueue.then(querySubscription);
    } catch (error) {
      if (!isCurrent()) return;
      setUsages((current) => ({ ...current, [accountId]: { status: "error", message: errorText(error) } }));
    } finally {
      setLoading(false);
    }
  }, [refreshRoutes]);

  // 只在账号面板打开时按序查询，切走或替换账号时取消旧列表的后续查询。
  const accountListKey =
    accounts?.map((account) => `${account.id}:${account.addedAt}:${account.invalid ? 1 : 0}`).join("\n") ?? "";
  useEffect(() => {
    if (!active) return;
    const list = accountsRef.current;
    if (list.length === 0) return;
    const session = createUsageSession();
    usageSession.current = session;
    void (async () => {
      // 额度和订阅各自串行、两队列可并行，慢订阅不会延误其他账号的额度。
      let queried = 0;
      for (const account of list) {
        if (session.cancelled) return;
        if (account.invalid) {
          // 失效账号不再查询额度，卡片直接显示本地失效原因。
          setUsages((current) => ({ ...current, [account.id]: invalidUsageSnapshot(account) }));
          continue;
        }
        if (queried > 0) {
          await new Promise((resolve) => setTimeout(resolve, USAGE_QUERY_STAGGER_MS));
          if (session.cancelled) return;
        }
        queried += 1;
        await refreshUsage(account.id, false);
      }
    })();
    return () => {
      session.cancelled = true;
      setUsagePending({});
    };
  }, [active, accountListKey, refreshUsage]);

  useOfficialAccountLoginPoll({
    loginId: login?.loginId,
    command: "poll_official_account_login",
    onSuccess: (result) => {
      applyResult(result);
      setLogin(null);
      onNotice({ tone: "success", text: result.warning ? `账号已添加；${result.warning}` : "官方账号已添加" });
    },
    onError: setLoginError,
    expiredMessage: "登录已过期，请重新开始",
    failedMessage: "登录失败",
  });
  useOfficialAccountLoginPoll({
    loginId: siwcLogin?.loginId,
    command: "poll_official_account_siwc",
    onSuccess: (result) => {
      applyResult(result);
      setSiwcLogin(null);
      onNotice({
        tone: result.warning ? "info" : "success",
        text: result.warning ? `已启用官方直连；${result.warning}` : "已启用官方直连，对话将通过 OpenAI 官方通道调用订阅",
      });
    },
    onError: setSiwcError,
    expiredMessage: "授权已过期，请重新开始",
    failedMessage: "授权失败",
  });

  async function startSiwc(account: OfficialAccount) {
    setPending(`siwc:${account.id}`);
    setSiwcError("");
    setSiwcCopied(false);
    try {
      const result = await invoke<LoginStart>("start_official_account_siwc", { accountId: account.id });
      setSiwcLogin({ ...result, accountId: account.id });
    } catch (error) {
      onNotice({ tone: "error", text: errorText(error) });
    } finally {
      setPending(null);
    }
  }

  async function closeSiwc() {
    const current = siwcLoginRef.current;
    setSiwcLogin(null);
    setSiwcError("");
    if (current) {
      try {
        await invoke("cancel_official_account_siwc", { loginId: current.loginId });
      } catch {
        // The session expires on its own; nothing to surface.
      }
    }
  }

  async function copySiwcUrl() {
    if (!siwcLogin) return;
    try {
      await navigator.clipboard.writeText(siwcLogin.authUrl);
      setSiwcCopied(true);
    } catch {
      setSiwcCopied(false);
      onNotice({ tone: "info", text: "无法访问剪贴板，请手动复制授权链接" });
    }
  }

  async function executeRemoveSiwc(account: OfficialAccount) {
    setPending(`siwc-remove:${account.id}`);
    try {
      const result = await invoke<OfficialAccountsResult>("remove_official_account_siwc", { accountId: account.id });
      applyResult(result);
      onNotice({
        tone: result.warning ? "info" : "success",
        text: result.warning ? `已停用官方直连；${result.warning}` : "已停用官方直连，对话恢复默认通道",
      });
    } catch (error) {
      onNotice({ tone: "error", text: errorText(error) });
    } finally {
      setPending(null);
    }
  }

  function handleRemoveSiwc(account: OfficialAccount) {
    const label = accountLabel(account);
    if (onRequestConfirmation) {
      onRequestConfirmation({
        action: "disable-official-account-siwc",
        title: `停用「${label}」的官方直连？`,
        description: "将撤销授权并恢复默认通道；账号的额度查询与登录不受影响。",
        confirmLabel: "停用直连",
        run: () => void executeRemoveSiwc(account),
      });
      return;
    }
    setConfirmSiwcAccount(account);
  }

  async function startLogin() {
    setPending("login");
    setLoginError("");
    setCopied(false);
    try {
      const result = await invoke<LoginStart>("start_official_account_login");
      setLogin(result);
    } catch (error) {
      onNotice({ tone: "error", text: errorText(error) });
    } finally {
      setPending(null);
    }
  }

  async function closeLogin() {
    const current = loginRef.current;
    setLogin(null);
    setLoginError("");
    if (current) {
      try {
        await invoke("cancel_official_account_login", { loginId: current.loginId });
      } catch {
        // The session expires on its own; nothing to surface.
      }
    }
  }

  async function copyAuthUrl() {
    if (!login) return;
    try {
      await navigator.clipboard.writeText(login.authUrl);
      setCopied(true);
    } catch {
      setCopied(false);
      onNotice({ tone: "info", text: "无法访问剪贴板，请手动复制登录链接" });
    }
  }

  function cancelManualFileRead() {
    manualFileReadSequenceRef.current += 1;
    setManualFileReading(false);
    setManualFileName("");
  }

  function openManual() {
    cancelManualFileRead();
    setManualError("");
    setManualInput("");
    if (manualFileInputRef.current) manualFileInputRef.current.value = "";
    setManualOpen(true);
  }

  function closeManual() {
    if (pending === "manual") return;
    cancelManualFileRead();
    setManualOpen(false);
    setManualInput("");
    setManualError("");
    if (manualFileInputRef.current) manualFileInputRef.current.value = "";
  }

  async function readManualFile(file: File) {
    const request = ++manualFileReadSequenceRef.current;
    setManualError("");
    setManualFileName("");
    setManualInput("");
    setManualFileReading(true);
    try {
      if (!file.name.toLowerCase().endsWith(".json")) {
        throw new Error("请选择 .json 格式的账号文件");
      }
      if (file.size > MANUAL_CREDENTIAL_MAX_BYTES) {
        throw new Error("账号文件不能超过 64 KiB");
      }
      const content = await file.text();
      if (request !== manualFileReadSequenceRef.current) return;
      setManualInput(content);
      setManualFileName(file.name);
    } catch (error) {
      if (request === manualFileReadSequenceRef.current) {
        setManualError(error instanceof Error ? error.message : `无法读取账号文件：${errorText(error)}`);
      }
    } finally {
      if (request === manualFileReadSequenceRef.current) setManualFileReading(false);
    }
  }

  async function submitManual() {
    const credential = manualInput.trim();
    if (manualFileReading) return;
    if (!credential) {
      setManualError("请粘贴 Refresh Token 或 OAuth JSON");
      return;
    }
    setPending("manual");
    setManualError("");
    try {
      const result = await invoke<OfficialAccountsResult>("import_official_account_credential", { credential });
      applyResult(result);
      cancelManualFileRead();
      setManualOpen(false);
      setManualInput("");
      onNotice({
        tone: result.warning ? "info" : "success",
        text: result.warning ? `账号已添加；${result.warning}` : "官方账号已添加",
      });
    } catch (error) {
      setManualError(errorText(error));
    } finally {
      setPending(null);
    }
  }

  async function exportAccount(account: OfficialAccount) {
    const pendingKey = `export:${account.id}`;
    setPending(pendingKey);
    try {
      const result = await invoke<OfficialAccountCredentialExport>(
        "export_official_account_credential",
        { accountId: account.id },
      );
      if (
        typeof result.fileName !== "string"
        || result.fileName.trim() === ""
        || typeof result.content !== "string"
        || result.content.trim() === ""
      ) {
        throw new Error("账号文件内容无效，请重试");
      }
      downloadResource(result.fileName, result.content, "application/json;charset=utf-8");
      onNotice({ tone: "success", text: "账号文件已导出，请妥善保管，不要分享给他人" });
    } catch (error) {
      onNotice({ tone: "error", text: errorText(error) });
    } finally {
      setPending((current) => current === pendingKey ? null : current);
    }
  }

  async function importCurrent() {
    setPending("import");
    try {
      const result = await invoke<OfficialAccountsResult>("import_current_codex_login");
      applyResult(result);
      onNotice({ tone: "success", text: "已导入当前 Codex 登录的官方账号" });
    } catch (error) {
      onNotice({ tone: "error", text: errorText(error) });
    } finally {
      setPending(null);
    }
  }

  // 卡片点击即切换默认账号；切换会改动 Codex 登录身份，先弹确认窗。
  function askSetDefault(account: OfficialAccount) {
    if (disabled) return;
    const label = accountLabel(account);
    if (onRequestConfirmation) {
      onRequestConfirmation({
        action: "set-default-official-account",
        title: `切换默认官方账号为「${label}」？`,
        description: "默认账号决定 Codex 的登录身份；本地路由会即时切换，其余登录态在重启后完全生效。",
        confirmLabel: "设为默认",
        run: () => void setDefault(account),
      });
      return;
    }
    setConfirmDefaultAccount(account);
  }

  async function setDefault(account: OfficialAccount) {
    setPending(`default:${account.id}`);
    try {
      const result = await invoke<OfficialAccountsResult>("set_default_official_account", { accountId: account.id });
      applyResult(result);
      onNotice({
        tone: result.warning ? "info" : "success",
        text: result.warning
          ? `已切换默认官方账号；${result.warning}`
          : result.restartRequired
            ? "已切换默认官方账号，Codex 重启后以该账号登录"
            : "已切换默认官方账号；本地路由已即时切换，Codex 其余登录态在重启后完全生效",
      });
    } catch (error) {
      onNotice({ tone: "error", text: errorText(error) });
      // 失败原因可能是账号已失效，重读列表即可显示失效标识并收起切换入口。
      void refresh(true);
    } finally {
      setPending(null);
    }
  }

  // 页面开启脱敏时，账号标签与提示统一使用脱敏后的邮箱。
  const accountLabel = useCallback(
    (account: OfficialAccount) => {
      const email = account.email?.trim();
      if (!email) return account.accountId || account.id;
      return maskSensitive ? maskEmail(email) : email;
    },
    [maskSensitive],
  );

  async function executeRemove(account: OfficialAccount) {
    setPending(`remove:${account.id}`);
    try {
      const result = await invoke<OfficialAccountsResult>("remove_official_account", { accountId: account.id });
      applyResult(result);
      onNotice({ tone: result.warning ? "info" : "success", text: result.warning ? `账号已移除；${result.warning}` : "官方账号已移除" });
    } catch (error) {
      onNotice({ tone: "error", text: errorText(error) });
    } finally {
      setPending(null);
    }
  }

  function handleRemove(account: OfficialAccount) {
    const label = accountLabel(account);
    const title = `移除官方账号「${label}」？`;
    const description = account.isDefault
      ? "它是当前默认账号，移除后 Codex 将退出该账号登录。"
      : "确定要移除该官方账号吗？移除后将无法继续使用该账号。";
    if (onRequestConfirmation) {
      onRequestConfirmation({
        action: "delete-official-account",
        title,
        description,
        confirmLabel: "移除账号",
        run: () => void executeRemove(account),
      });
      return;
    }
    setConfirmAccount(account);
  }

  const disabled = isBusy || pending !== null;
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 2000);
    return () => window.clearTimeout(timer);
  }, [copied]);
  useEffect(() => {
    if (!siwcCopied) return;
    const timer = window.setTimeout(() => setSiwcCopied(false), 2000);
    return () => window.clearTimeout(timer);
  }, [siwcCopied]);

  return (
    <div className="official-accounts-panel" aria-label="官方账号">
      <div className="official-accounts-header">
        <div className="official-accounts-heading-text">
          <span className="official-accounts-title">官方账号</span>
          <small className="official-accounts-subtitle">
            管理 ChatGPT 账号，查看使用额度和套餐到期时间
          </small>
        </div>
        <div className="official-accounts-actions">
          <Tooltip content="把 Codex 里已登录的 ChatGPT 账号加入列表">
            <Button variant="link" color="primary" size="xs" disabled={disabled} loading={pending === "import"} onClick={() => void importCurrent()}>
              <IconLogin size={13} aria-hidden="true" />
              <span>导入当前登录</span>
            </Button>
          </Tooltip>
          <Tooltip content="粘贴 Refresh Token 或 OAuth JSON">
            <Button variant="link" color="primary" size="xs" disabled={disabled} onClick={openManual}>
              <IconClipboard size={13} aria-hidden="true" />
              <span>手动输入</span>
            </Button>
          </Tooltip>
          <Button variant="default" size="xs" disabled={disabled} loading={pending === "login"} onClick={() => void startLogin()}>
            <IconPlus size={13} aria-hidden="true" />
            <span>添加账号</span>
          </Button>
        </div>
      </div>

      {loadError && <small className="official-accounts-error" role="alert">{loadError}</small>}
      {accounts === null && !loadError && (
        <small className="official-accounts-empty" role="status">正在读取官方账号…</small>
      )}
      {accounts && accounts.length === 0 && !loadError && (
        <div className="official-accounts-empty">
          <strong>尚未添加官方账号</strong>
          <span>添加后每个账号都会成为一条官方线路，设为默认只决定 Codex 的登录身份和页头额度来源。</span>
        </div>
      )}

      {accounts && accounts.length > 0 && (
        <ul className={`official-account-list${accounts.some((account) => hasResetCredits(usages[account.id])) ? " has-reset-credits" : ""}`}>
          {accounts.map((account) => {
            const label = accountLabel(account);
            // 账号记录里的套餐只反映添加账号时的登录信息。额度查询每次都带
            // 官方当前的套餐，有它时以它为准，降级后才不会继续显示 Pro。
            const snapshotPlan = usages[account.id]?.status === "ok" ? usages[account.id]?.planType : undefined;
            const planType = snapshotPlan || account.planType;
            const plan = formatPlan(planType);
            const usageSnapshot = usages[account.id] ?? null;
            const subscription = usageSnapshot?.subscription;
            const usageLoading = Boolean(usagePending[account.id]);
            const siwcStatus = account.siwcStatus ?? "none";
            const siwcBusy = pending === `siwc:${account.id}` || pending === `siwc-remove:${account.id}`;
            // 后端标记失效或额度查询刚发现凭据被拒时，额度行换成失效交互。
            const usageInvalid =
              Boolean(account.invalid) ||
              usageSnapshot?.reason === "official_account_invalid" ||
              usageSnapshot?.reason === "official_account_credential_rejected";
            const usageInvalidText =
              usageSnapshot?.reason === "official_account_credential_rejected"
                ? "官方已拒绝该账号的凭据，需要重新添加"
                : account.invalidReason || usageSnapshot?.message || "账号凭据已失效";
            const switchable = !account.isDefault && !account.invalid;
            const siwcTip =
              siwcStatus === "active"
                ? "官方直连已启用，对话走 OpenAI 官方通道；点击停用并撤销授权，恢复默认通道"
                : siwcStatus === "invalid"
                  ? `${account.siwcInvalidReason || "官方直连授权已失效"}，点击重新授权`
                  : "通过 Sign in with ChatGPT 二次授权，对话走 OpenAI 官方通道；额度查询等继续使用现有登录";
            const initial = (label.match(/[\p{L}\p{N}]/u)?.[0] ?? "?").toUpperCase();
            return (
              <li
                key={account.id}
                className={`official-account-item${account.isDefault ? " is-default" : ""}${account.invalid ? " is-invalid" : ""}${switchable ? " is-switchable" : ""}`}
                onClick={switchable ? (event) => {
                  if ((event.target as HTMLElement).closest("button, a, input, textarea")) return;
                  // 拖选文本时的点击不弹确认窗。
                  if (window.getSelection()?.toString()) return;
                  askSetDefault(account);
                } : undefined}
              >
                <div className="official-account-identity">
                  <span className="official-account-avatar" aria-hidden="true">{initial}</span>
                  <div className="official-account-main">
                    <div className="official-account-line">
                      <strong title={label}>{label}</strong>
                      {account.isDefault && (
                        <span
                          className={`official-account-default-corner${account.invalid ? " is-invalid" : officialAccountAvailable ? " is-ready" : " is-pending"}`}
                          title={
                            account.invalid
                              ? "默认官方账号（凭据已失效）"
                              : officialAccountAvailable
                                ? "默认官方账号，Codex 以此账号登录"
                                : "默认官方账号，Codex 重启后生效"
                          }
                        >
                          默认
                        </span>
                      )}
                    </div>
                    <div className="official-account-tags">
                      {plan && (
                        <span className={planTagClass(planType)}>
                          {isProPlan(planType) ? (
                            <IconSparkles size={11} stroke={2.2} className="official-account-plan-icon" aria-hidden="true" />
                          ) : null}
                          <span>{plan}</span>
                        </span>
                      )}
                      {account.invalid && (
                        <Badge variant="destructive" title={account.invalidReason}>
                          已失效
                        </Badge>
                      )}
                      {!account.invalid && (
                        <Tooltip content={siwcTip} asChild>
                          <button
                            type="button"
                            className={`official-account-siwc-chip is-${siwcStatus}`}
                            disabled={disabled || siwcBusy}
                            aria-label={
                              siwcStatus === "active"
                                ? "停用官方直连"
                                : siwcStatus === "invalid"
                                  ? "重新授权官方直连"
                                  : "启用官方直连"
                            }
                            onClick={() =>
                              siwcStatus === "active" ? handleRemoveSiwc(account) : void startSiwc(account)
                            }
                          >
                            {siwcBusy ? (
                              <IconLoader2 size={11} className="animate-spin" aria-hidden="true" />
                            ) : siwcStatus === "active" ? (
                              <IconBrandOpenai size={11} aria-hidden="true" />
                            ) : siwcStatus === "invalid" ? (
                              <IconAlertCircle size={11} aria-hidden="true" />
                            ) : (
                              <IconPlus size={11} aria-hidden="true" />
                            )}
                            <span>{siwcStatus === "invalid" ? "直连已失效" : "官方直连"}</span>
                          </button>
                        </Tooltip>
                      )}
                      {!usageInvalid && subscription && (
                        <small className="official-account-expiry" title={subscription === "loading" ? undefined : subscription.error}>
                          {formatSubscriptionExpiry(subscription)}
                        </small>
                      )}
                    </div>
                  </div>
                </div>
                <div className="official-account-controls">
                  {switchable && (
                    <Tooltip content="设为默认账号，Codex 将以此账号登录">
                      <Button
                        variant="link"
                        size="icon-sm"
                        className="official-account-set-default-btn"
                        disabled={disabled}
                        loading={pending === `default:${account.id}`}
                        aria-label={`将 ${label} 设为默认官方账号`}
                        onClick={() => askSetDefault(account)}
                      >
                        <IconUserCheck size={14} aria-hidden="true" />
                      </Button>
                    </Tooltip>
                  )}
                  {!account.invalid && !usageInvalid && (
                    <Tooltip content={usageLoading ? "正在刷新额度和套餐…" : "刷新额度和套餐到期时间"}>
                      <Button
                        variant="link"
                        size="icon-sm"
                        className="official-account-usage-refresh-btn"
                        disabled={disabled || usageLoading}
                        aria-label={usageLoading ? "正在刷新额度" : "刷新额度"}
                        aria-description="同时刷新套餐到期时间"
                        aria-busy={usageLoading}
                        onClick={() => void refreshUsage(account.id, true)}
                      >
                        <IconRefresh size={14} className={usageLoading ? "animate-spin" : undefined} aria-hidden="true" />
                      </Button>
                    </Tooltip>
                  )}
                  <Tooltip content="导出账号文件；文件含登录凭据，请妥善保管">
                    <Button
                      variant="link"
                      size="icon-sm"
                      className="official-account-export-btn"
                      disabled={disabled}
                      loading={pending === `export:${account.id}`}
                      aria-label={`导出官方账号 ${label}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        void exportAccount(account);
                      }}
                    >
                      <IconDownload size={14} aria-hidden="true" />
                    </Button>
                  </Tooltip>
                  <Button
                    variant="link"
                    color="danger"
                    size="icon-sm"
                    className="official-account-delete-btn"
                    disabled={disabled}
                    loading={pending === `remove:${account.id}`}
                    onClick={(event) => {
                      event.stopPropagation();
                      void handleRemove(account);
                    }}
                    aria-label={`移除官方账号 ${label}`}
                    title="移除账号"
                  >
                    <IconTrash size={14} aria-hidden="true" />
                  </Button>
                </div>
                <div className={`official-account-usage-container${usageSnapshot?.stale ? " is-stale" : ""}`}>
                  {usageInvalid ? (
                    <small className="official-account-usage is-error">
                      <IconAlertCircle size={12} className="official-account-usage-error-icon" aria-hidden="true" />
                      <span>{usageInvalidText}</span>
                      <button
                        type="button"
                        className="official-account-usage-action"
                        disabled={disabled}
                        onClick={(event) => {
                          event.stopPropagation();
                          void startLogin();
                        }}
                      >
                        重新添加
                      </button>
                      <button
                        type="button"
                        className="official-account-usage-action"
                        disabled={disabled}
                        onClick={(event) => {
                          event.stopPropagation();
                          void handleRemove(account);
                        }}
                      >
                        移除账号
                      </button>
                    </small>
                  ) : (
                    <UsageLine
                      snapshot={usageSnapshot}
                      onRetry={usageLoading ? undefined : () => void refreshUsage(account.id, true)}
                    />
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}

      <Dialog open={login !== null} onOpenChange={(open) => { if (!open) void closeLogin(); }}>
        <DialogContent className="official-login-dialog" container={popupContainer}>
          <DialogHeader>
            <DialogTitle>添加官方账号</DialogTitle>
            <DialogDescription>
              {login?.browserOpened === false
                ? "未能自动打开浏览器，请复制下方链接手动打开并完成 ChatGPT 登录。"
                : "已在系统浏览器打开 ChatGPT 登录页，完成登录后会自动回到这里。"}
            </DialogDescription>
          </DialogHeader>
          <div className="official-login-body">
            <code className="official-login-url" title={login?.authUrl}>{login?.authUrl}</code>
            {loginError
              ? <small className="official-accounts-error" role="alert">{loginError}</small>
              : <small className="official-login-waiting">等待浏览器完成登录…（10 分钟内有效）</small>}
          </div>
          <DialogFooter>
            <Button variant="outline" size="sm" onClick={() => void copyAuthUrl()}>
              {copied ? "已复制" : "复制登录链接"}
            </Button>
            {loginError ? (
              <Button size="sm" onClick={() => void startLogin()}>重新开始</Button>
            ) : (
              <Button variant="secondary" size="sm" onClick={() => void closeLogin()}>取消</Button>
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={siwcLogin !== null} onOpenChange={(open) => { if (!open) void closeSiwc(); }}>
        <DialogContent className="official-login-dialog" container={popupContainer}>
          <DialogHeader>
            <DialogTitle>启用官方直连</DialogTitle>
            <DialogDescription>
              {siwcLogin?.browserOpened === false
                ? "未能自动打开浏览器，请复制下方链接手动打开并完成授权。"
                : "已在系统浏览器打开授权页。授权后将通过 OpenAI 官方通道调用你的 ChatGPT 订阅，完成后会自动回到这里。"}
            </DialogDescription>
          </DialogHeader>
          <div className="official-login-body">
            <code className="official-login-url" title={siwcLogin?.authUrl}>{siwcLogin?.authUrl}</code>
            {siwcError
              ? <small className="official-accounts-error" role="alert">{siwcError}</small>
              : <small className="official-login-waiting">等待浏览器完成授权…（10 分钟内有效）</small>}
          </div>
          <DialogFooter>
            <Button variant="outline" size="sm" onClick={() => void copySiwcUrl()}>
              {siwcCopied ? "已复制" : "复制授权链接"}
            </Button>
            {siwcError ? (
              <Button size="sm" onClick={() => {
                const account = accountsRef.current.find((item) => item.id === siwcLogin?.accountId);
                setSiwcLogin(null);
                if (account) void startSiwc(account);
              }}>重新开始</Button>
            ) : (
              <Button variant="secondary" size="sm" onClick={() => void closeSiwc()}>取消</Button>
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={manualOpen} onOpenChange={(open) => { if (!open) closeManual(); }}>
        <DialogContent
          className="sm:w-[520px]"
          container={popupContainer}
          onEscapeKeyDown={(event) => { if (pending === "manual") event.preventDefault(); }}
          onPointerDownOutside={(event) => { if (pending === "manual") event.preventDefault(); }}
        >
          <DialogHeader>
            <DialogTitle>手动添加官方账号</DialogTitle>
            <DialogDescription>
              粘贴 Refresh Token 或 OAuth JSON，也可以选择其他 Codey 导出的账号文件。只含 Refresh Token 时会向官方换取登录；已含 access token 的 JSON 直接保存，不会轮换来源令牌。
            </DialogDescription>
          </DialogHeader>
          <div className="official-login-body">
            <div className="official-manual-file-row">
              <Button
                variant="outline"
                size="sm"
                disabled={pending === "manual" || manualFileReading}
                loading={manualFileReading}
                onClick={() => manualFileInputRef.current?.click()}
              >
                <IconFolderOpen size={14} aria-hidden="true" />
                {manualFileReading ? "正在读取" : "选择账号文件"}
              </Button>
              <span className="official-manual-file-help">
                仅支持 .json，最多 64 KiB
              </span>
              <input
                ref={manualFileInputRef}
                type="file"
                accept=".json,application/json"
                className="sr-only"
                aria-label="选择 Codey 导出的账号文件"
                disabled={pending === "manual" || manualFileReading}
                onChange={(event) => {
                  const file = event.target.files?.[0];
                  event.target.value = "";
                  if (file) void readManualFile(file);
                }}
              />
            </div>
            <TextArea
              aria-label="Refresh Token 或 OAuth JSON"
              aria-invalid={Boolean(manualError)}
              error={Boolean(manualError)}
              autoFocus
              autoComplete="off"
              className="min-h-[148px] resize-y font-mono text-xs leading-relaxed"
              disabled={pending === "manual"}
              placeholder="Refresh Token 或 OAuth JSON"
              spellCheck={false}
              value={manualInput}
              onChange={(event) => {
                if (manualFileReading) cancelManualFileRead();
                setManualFileName("");
                setManualInput(event.target.value);
                if (manualError) setManualError("");
              }}
            />
            {manualFileName ? (
              <small className="official-manual-file-loaded">
                已载入 {manualFileName}，请检查内容后添加
              </small>
            ) : null}
            {manualError ? <small className="official-accounts-error" role="alert">{manualError}</small> : null}
          </div>
          <DialogFooter>
            <Button variant="outline" size="sm" disabled={pending === "manual"} onClick={closeManual}>取消</Button>
            <Button size="sm" disabled={disabled || manualFileReading || manualInput.trim() === ""} loading={pending === "manual"} onClick={() => void submitManual()}>
              添加
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={confirmDefaultAccount !== null} onOpenChange={(open) => { if (!open) setConfirmDefaultAccount(null); }}>
        <DialogContent className="confirmation-dialog" container={popupContainer}>
          <DialogHeader>
            <DialogTitle>
              {confirmDefaultAccount ? `切换默认官方账号为「${accountLabel(confirmDefaultAccount)}」？` : "切换默认官方账号？"}
            </DialogTitle>
            <DialogDescription>
              默认账号决定 Codex 的登录身份；本地路由会即时切换，其余登录态在重启后完全生效。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setConfirmDefaultAccount(null)}>取消</Button>
            <Button
              disabled={disabled}
              loading={confirmDefaultAccount ? pending === `default:${confirmDefaultAccount.id}` : false}
              onClick={() => {
                const target = confirmDefaultAccount;
                setConfirmDefaultAccount(null);
                if (target) void setDefault(target);
              }}
            >
              设为默认
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={confirmSiwcAccount !== null} onOpenChange={(open) => { if (!open) setConfirmSiwcAccount(null); }}>
        <DialogContent className="confirmation-dialog" container={popupContainer}>
          <DialogHeader>
            <DialogTitle>
              {confirmSiwcAccount ? `停用「${accountLabel(confirmSiwcAccount)}」的官方直连？` : "停用官方直连？"}
            </DialogTitle>
            <DialogDescription>
              将撤销授权并恢复默认通道；账号的额度查询与登录不受影响。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setConfirmSiwcAccount(null)}>取消</Button>
            <Button
              variant="destructive"
              disabled={disabled}
              loading={confirmSiwcAccount ? pending === `siwc-remove:${confirmSiwcAccount.id}` : false}
              onClick={() => {
                const target = confirmSiwcAccount;
                setConfirmSiwcAccount(null);
                if (target) void executeRemoveSiwc(target);
              }}
            >
              停用直连
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={confirmAccount !== null} onOpenChange={(open) => { if (!open) setConfirmAccount(null); }}>
        <DialogContent className="confirmation-dialog" container={popupContainer}>
          <DialogHeader>
            <DialogTitle>
              {confirmAccount ? `移除官方账号「${accountLabel(confirmAccount)}」？` : "移除官方账号？"}
            </DialogTitle>
            <DialogDescription>
              {confirmAccount?.isDefault
                ? "它是当前默认账号，移除后 Codex 将退出该账号登录。"
                : "确定要移除该官方账号吗？移除后将无法继续使用该账号。"}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setConfirmAccount(null)}>取消</Button>
            <Button
              variant="destructive"
              disabled={disabled}
              loading={confirmAccount ? pending === `remove:${confirmAccount.id}` : false}
              onClick={() => {
                const target = confirmAccount;
                setConfirmAccount(null);
                if (target) void executeRemove(target);
              }}
            >
              <IconTrash aria-hidden="true" />
              移除账号
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

export const OfficialAccountsPanel = memo(OfficialAccountsPanelComponent);

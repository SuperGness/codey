export const CODEY_API_COMMANDS = [
  "load_codey_config",
  "save_codey_config",
  "sync_current_provider",
  "set_route_enabled",
  "reorder_route_models",
  "delete_route",
  "fetch_route_models",
  "save_selected_models",
  "save_default_model",
  "save_official_route_models",
  "runtime_status",
  "get_olem_status",
  "discover_local_olem",
  "pick_local_olem",
  "check_local_olem_version",
  "verify_local_olem",
  "check_olem_update",
  "install_olem",
  "remove_olem",
  "unmanage_olem",
  "query_olem_gain",
  "open_olem_repository",
  "open_route_request_logs",
  "query_route_request_logs",
  "query_route_request_log_stats",
  "query_route_request_log_models",
  "query_official_account_usage",
  "query_official_account_subscription",
  "store_official_account_usage",
  "list_official_accounts",
  "refresh_official_account_routes",
  "start_official_account_login",
  "poll_official_account_login",
  "cancel_official_account_login",
  "import_current_codex_login",
  "import_official_account_credential",
  "export_official_account_credential",
  "set_default_official_account",
  "remove_official_account",
  "start_official_account_siwc",
  "poll_official_account_siwc",
  "cancel_official_account_siwc",
  "remove_official_account_siwc",
  "clear_route_request_logs",
  "restart_codey",
  "test_notification_channel",
  "start_wechat_claw_login",
  "poll_wechat_claw_login",
  "optimize_prompt",
  "test_prompt_optimization",
  "fetch_prompt_optimization_models",
  "check_for_updates",
  "get_device_machine_no",
  "download_update",
  "install_downloaded_update",
  "update_install_report",
  "plugin_marketplace_status",
  "repair_plugin_marketplace",
  "repair_codex_config",
  "list_codey_plugins",
  "get_codey_plugin_host_info",
  "validate_codey_plugin_config",
  "get_codey_plugin_config_file",
  "select_codey_plugin_package",
  "inspect_codey_plugin",
  "install_codey_plugin",
  "set_codey_plugin_enabled",
  "save_codey_plugin_config_file",
  "uninstall_codey_plugin",
  "open_codey_plugin_directory",
  "open_codey_plugin_logs",
  "clear_codey_plugin_logs",
  "invoke_codey_plugin",
  "codex_extensions",
  "scan_storage_cleanup",
  "cancel_storage_cleanup_scan",
  "get_storage_cleanup_scan_progress",
  "execute_storage_cleanup",
  "reveal_storage_cleanup_path",
] as const;

export type CodeyApiCommand = (typeof CODEY_API_COMMANDS)[number];

const codeyApiCommandSet = new Set<string>(CODEY_API_COMMANDS);

export function isCodeyApiCommand(command: string): command is CodeyApiCommand {
  return codeyApiCommandSet.has(command);
}

export function codeyApiPath(command: string): `/api/${CodeyApiCommand}` {
  if (!isCodeyApiCommand(command)) {
    throw new Error(`不允许的 Codey API 命令：${command}`);
  }
  return `/api/${command}`;
}

declare global {
  interface Window {
    __codeyInvokeApi?: (
      command: CodeyApiCommand,
      args: Record<string, unknown>,
    ) => Promise<unknown>;
  }
}

/** A request the Codey bridge answered with an explicit failure. */
class CodeyApiError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "CodeyApiError";
  }
}

export async function invoke<T>(
  command: CodeyApiCommand,
  args: Record<string, unknown> = {},
): Promise<T> {
  if (typeof window.__codeyInvokeApi !== "function") {
    throw new Error("Codey bridge 尚未连接，请退出 Codex 后重新启动 Codey");
  }
  const value = await window.__codeyInvokeApi(command, args) as { status?: string; message?: string };
  if (value?.status === "failed") {
    throw new CodeyApiError(value.message || "Codey bridge 请求失败");
  }
  return value as T;
}

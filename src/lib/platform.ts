import { isTauriMode } from "@/lib/transport"

export function isMacPlatform(): boolean {
  return typeof navigator !== "undefined" && /Mac/i.test(navigator.platform)
}

/** The main window and detached knowledge/design spaces draw under the native title bar. */
export function usesMacOverlayTitleBar(windowType: string | null): boolean {
  return (
    isTauriMode() &&
    isMacPlatform() &&
    (!windowType || windowType === "main" || windowType === "space")
  )
}

/**
 * Linux 桌面壳（Tauri + WebKitGTK）判定。
 *
 * 平台在运行期不变，调用方可放心在模块顶层求值一次并缓存。
 * isTauriMode() 为 true 时必有 window/navigator，无需再判 navigator 存在。
 */
export function isLinuxDesktop(): boolean {
  return isTauriMode() && /\bLinux\b/.test(navigator.userAgent)
}

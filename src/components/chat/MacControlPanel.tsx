import type { ChatStopControl } from "./SideChatPanel"
import { RightPanelShell } from "./right-panel/RightPanelShell"
import { MacControlPanelContent } from "./MacControlPanelContent"

interface MacControlPanelProps {
  stopControl?: ChatStopControl | null
  visible?: boolean
  sessionId?: string | null
  collapsed?: boolean
  animateOnMount?: boolean
  onClose: () => void
  /** Switch to the in-app floating window. */
  onFloat?: () => void
}

/** Docked container: RightPanelShell + shared MacControlPanelContent. */
export default function MacControlPanel({
  sessionId,
  collapsed = false,
  stopControl,
  visible = true,
  animateOnMount = false,
  onClose,
  onFloat,
}: MacControlPanelProps) {
  return (
    <RightPanelShell
      collapsed={collapsed}
      animateOnMount={animateOnMount}
      contentKey={`mac-control:${sessionId ?? ""}`}
    >
      <MacControlPanelContent
        variant="docked"
        sessionId={sessionId}
        active={visible && !collapsed}
        stopControl={stopControl}
        onClose={onClose}
        onFloat={onFloat}
        integrated
      />
    </RightPanelShell>
  )
}

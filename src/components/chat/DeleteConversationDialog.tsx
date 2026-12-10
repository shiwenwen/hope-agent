import { useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslation } from "react-i18next"
import { toast } from "sonner"

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { logger } from "@/lib/logger"
import { getTransport } from "@/lib/transport-provider"
import type { SessionMeta } from "@/types/chat"

interface DeleteConversationDialogProps {
  target: Pick<SessionMeta, "id" | "title"> | null
  onClose: () => void
  onDeleted: (sessionId: string) => void
  onCloseAutoFocus?: (event: Event) => void
}

export function DeleteConversationDialog({
  target,
  onClose,
  onDeleted,
  onCloseAutoFocus,
}: DeleteConversationDialogProps) {
  const { t } = useTranslation()
  const [deleting, setDeleting] = useState(false)
  const title = target?.title || t("chat.untitledSession")

  async function confirmDelete(event: React.MouseEvent) {
    event.preventDefault()
    if (!target || deleting) return
    setDeleting(true)
    try {
      await getTransport().call("delete_session_cmd", { sessionId: target.id })
    } catch (error) {
      logger.error("session", "DeleteConversationDialog::delete", "Failed to delete session", error)
      toast.error(t("settings.conversationArchive.deleteFailed"), { description: title })
      return
    } finally {
      setDeleting(false)
    }
    onDeleted(target.id)
    onClose()
    toast.success(t("settings.conversationArchive.deleted"), { description: title })
  }

  return (
    <AlertDialog open={target !== null} onOpenChange={(open) => !open && !deleting && onClose()}>
      <AlertDialogContent aria-busy={deleting} onCloseAutoFocus={onCloseAutoFocus}>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("settings.conversationArchive.deleteTitle")}</AlertDialogTitle>
          <AlertDialogDescription>
            {t("settings.conversationArchive.deleteWarning", { title })}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={deleting}>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction
            className="gap-2 bg-destructive text-destructive-foreground hover:bg-destructive/90"
            onClick={confirmDelete}
            disabled={deleting}
          >
            {deleting && <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />}
            {t("settings.conversationArchive.deletePermanently")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

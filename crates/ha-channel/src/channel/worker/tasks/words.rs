//! Locale order follows ha_core::i18n::SUPPORTED_LOCALES.
use super::super::menu::tr;

pub(crate) fn tasks() -> &'static str {
    tr([
        "定时任务",
        "排程任務",
        "Scheduled tasks",
        "スケジュールタスク",
        "예약 작업",
        "Tareas programadas",
        "Tarefas agendadas",
        "Задачи по расписанию",
        "المهام المجدولة",
        "Zamanlanmış görevler",
        "Tác vụ theo lịch",
        "Tugas berjadual",
    ])
}

pub(crate) fn history() -> &'static str {
    tr([
        "历史成果",
        "歷史成果",
        "Run history",
        "実行履歴",
        "실행 기록",
        "Historial",
        "Histórico",
        "История запусков",
        "سجل التشغيل",
        "Çalışma geçmişi",
        "Lịch sử chạy",
        "Sejarah tugas",
    ])
}

pub(crate) fn retime() -> &'static str {
    tr([
        "调整时间",
        "調整時間",
        "Change time",
        "時刻を変更",
        "시간 변경",
        "Cambiar hora",
        "Alterar horário",
        "Изменить время",
        "تعديل الوقت",
        "Saati değiştir",
        "Đổi giờ",
        "Tukar masa",
    ])
}

pub(crate) fn pause() -> &'static str {
    tr([
        "暂停",
        "暫停",
        "Pause",
        "一時停止",
        "일시 중지",
        "Pausar",
        "Pausar",
        "Приостановить",
        "إيقاف مؤقت",
        "Duraklat",
        "Tạm dừng",
        "Jeda",
    ])
}

pub(crate) fn resume() -> &'static str {
    tr([
        "恢复",
        "恢復",
        "Resume",
        "再開",
        "재개",
        "Reanudar",
        "Retomar",
        "Возобновить",
        "استئناف",
        "Sürdür",
        "Tiếp tục",
        "Sambung",
    ])
}

pub(crate) fn active() -> &'static str {
    tr([
        "已启用",
        "已啟用",
        "Active",
        "有効",
        "활성",
        "Activa",
        "Ativa",
        "Активна",
        "نشطة",
        "Etkin",
        "Đang bật",
        "Aktif",
    ])
}

pub(crate) fn paused() -> &'static str {
    tr([
        "已暂停",
        "已暫停",
        "Paused",
        "一時停止中",
        "일시 중지됨",
        "En pausa",
        "Pausada",
        "Приостановлена",
        "متوقفة مؤقتًا",
        "Duraklatıldı",
        "Tạm dừng",
        "Dijeda",
    ])
}

pub(crate) fn disabled() -> &'static str {
    tr([
        "已停用",
        "已停用",
        "Disabled",
        "無効",
        "비활성화됨",
        "Desactivada",
        "Desativada",
        "Отключена",
        "معطّلة",
        "Devre dışı",
        "Đã tắt",
        "Dilumpuhkan",
    ])
}

pub(crate) fn done() -> &'static str {
    tr([
        "已完成",
        "已完成",
        "Completed",
        "完了",
        "완료",
        "Completada",
        "Concluída",
        "Завершена",
        "مكتملة",
        "Tamamlandı",
        "Đã xong",
        "Selesai",
    ])
}

pub(crate) fn missed() -> &'static str {
    tr([
        "已错过",
        "已錯過",
        "Missed",
        "未実行",
        "놓침",
        "Omitida",
        "Perdida",
        "Пропущена",
        "فائتة",
        "Kaçırıldı",
        "Đã lỡ",
        "Terlepas",
    ])
}

pub(crate) fn running() -> &'static str {
    tr([
        "正在运行",
        "正在執行",
        "Running",
        "実行中",
        "실행 중",
        "En curso",
        "Em andamento",
        "Выполняется",
        "قيد التشغيل",
        "Çalışıyor",
        "Đang chạy",
        "Sedang berjalan",
    ])
}

pub(crate) fn daily() -> &'static str {
    tr([
        "每天",
        "每天",
        "Daily",
        "毎日",
        "매일",
        "Cada día",
        "Diariamente",
        "Ежедневно",
        "يوميًا",
        "Her gün",
        "Hằng ngày",
        "Harian",
    ])
}

pub(crate) fn every() -> &'static str {
    tr([
        "每隔",
        "每隔",
        "Every",
        "間隔",
        "간격",
        "Cada",
        "A cada",
        "Интервал",
        "كل",
        "Her",
        "Mỗi",
        "Setiap",
    ])
}

pub(crate) fn next_run() -> &'static str {
    tr([
        "下次执行",
        "下次執行",
        "Next run",
        "次回実行",
        "다음 실행",
        "Próxima ejecución",
        "Próxima execução",
        "Следующий запуск",
        "التشغيل التالي",
        "Sonraki çalışma",
        "Lần chạy tiếp theo",
        "Seterusnya",
    ])
}

pub(crate) fn confirm() -> &'static str {
    tr([
        "确认修改",
        "確認修改",
        "Confirm change",
        "変更を確定",
        "변경 확인",
        "Confirmar cambio",
        "Confirmar alteração",
        "Подтвердить",
        "تأكيد التغيير",
        "Onayla",
        "Xác nhận",
        "Sahkan",
    ])
}

pub(crate) fn cancel() -> &'static str {
    tr([
        "取消",
        "取消",
        "Cancel",
        "キャンセル",
        "취소",
        "Cancelar",
        "Cancelar",
        "Отмена",
        "إلغاء",
        "İptal",
        "Hủy",
        "Batal",
    ])
}

pub(crate) fn saved() -> &'static str {
    tr([
        "已保存",
        "已儲存",
        "Saved",
        "保存しました",
        "저장됨",
        "Guardado",
        "Salvo",
        "Сохранено",
        "تم الحفظ",
        "Kaydedildi",
        "Đã lưu",
        "Disimpan",
    ])
}

pub(crate) fn no_tasks() -> &'static str {
    tr(["此私聊还没有定时任务。在桌面端将任务结果发送到这里，或将任务绑定到当前会话。", "此私聊尚無排程任務。在桌面端將結果傳送到這裡或綁定目前對話。", "No tasks here yet. Choose this chat for delivery or schedule a turn in this session on desktop.", "タスクがありません。デスクトップでこのチャットを配信先にするか、この会話にタスクを設定してください。", "작업이 없습니다. 데스크톱에서 이 대화로 결과를 보내거나 세션 작업을 설정하세요.", "Sin tareas. Elige este chat como destino o programa un turno en esta sesión desde el escritorio.", "Sem tarefas. No computador, escolha este chat para entregas ou agende um turno nesta sessão.", "Задач нет. На компьютере выберите этот чат для доставки или запланируйте ход в этой беседе.", "لا توجد مهام. اختر هذه المحادثة لتسليم النتائج أو جدولة دور فيها من سطح المكتب.", "Görev yok. Masaüstünde bu sohbeti teslim hedefi seçin veya bu oturumda bir tur planlayın.", "Chưa có tác vụ. Trên máy tính, chọn gửi kết quả vào đây hoặc đặt lịch trong phiên này.", "Tiada tugas. Pilih sembang ini untuk penghantaran atau jadualkan giliran sesi pada komputer."])
}

pub(crate) fn private_only() -> &'static str {
    tr([
        "请在微信、飞书或 Telegram 的工作机器人私聊中使用。",
        "請在微信、飛書或 Telegram 的工作機器人私聊中使用。",
        "Use a direct chat with your WeChat, Feishu or Telegram work bot.",
        "WeChat、Feishu、Telegram の業務ボットとの個別チャットで使用してください。",
        "WeChat, Feishu 또는 Telegram 업무 봇과의 개인 대화에서 사용하세요.",
        "Usa un chat privado con el bot de trabajo de WeChat, Feishu o Telegram.",
        "Use o chat privado do bot de trabalho do WeChat, Feishu ou Telegram.",
        "Откройте личный чат с рабочим ботом WeChat, Feishu или Telegram.",
        "افتح محادثة خاصة مع روبوت العمل في WeChat أو Feishu أو Telegram.",
        "WeChat, Feishu veya Telegram iş botuyla özel sohbette kullanın.",
        "Hãy nhắn riêng cho bot công việc WeChat, Feishu hoặc Telegram.",
        "Gunakan sembang peribadi dengan bot kerja WeChat, Feishu atau Telegram.",
    ])
}

pub(crate) fn authorize() -> &'static str {
    tr(["请让所有者在桌面端「设置 → IM 渠道 → 编辑账号 → 任务管理者」中添加你的发送者 ID", "請擁有者在桌面端「設定 → IM 頻道 → 編輯帳號 → 任務管理者」加入你的傳送者 ID", "Ask the owner to add your sender ID in Settings → IM channels → Edit account → Task managers", "所有者に設定 → IM チャンネル → アカウント編集 → タスク管理者で送信者 ID の追加を依頼してください", "소유자에게 설정 → IM 채널 → 계정 편집 → 작업 관리자에 발신자 ID를 추가해 달라고 요청하세요", "Pide al propietario que añada tu ID en Ajustes → Canales IM → Editar cuenta → Gestores de tareas", "Peça ao proprietário que inclua seu ID em Configurações → Canais IM → Editar conta → Gestores de tarefas", "Попросите владельца добавить ваш ID в Настройки → Каналы IM → Изменить → Управляющие задачами", "اطلب من المالك إضافة معرّفك في الإعدادات ← قنوات IM ← تعديل الحساب ← مديرو المهام", "Sahibinden Ayarlar → IM kanalları → Hesap düzenle → Görev yöneticileri bölümüne kimliğinizi eklemesini isteyin", "Nhờ chủ sở hữu thêm ID ở Cài đặt → Kênh IM → Sửa tài khoản → Người quản lý tác vụ", "Minta pemilik tambah ID anda dalam Tetapan → Saluran IM → Edit akaun → Pengurus tugas"])
}

pub(crate) fn none_yet() -> &'static str {
    tr([
        "暂无执行记录",
        "暫無執行記錄",
        "No runs yet",
        "実行履歴なし",
        "실행 기록 없음",
        "Sin ejecuciones",
        "Sem execuções",
        "Нет запусков",
        "لا توجد عمليات تشغيل",
        "Henüz çalışmadı",
        "Chưa có lần chạy",
        "Belum dijalankan",
    ])
}

pub(crate) fn desktop() -> &'static str {
    tr([
        "请在桌面端检查任务设置。",
        "請在桌面端檢查任務設定。",
        "Check the task settings on desktop.",
        "デスクトップでタスク設定を確認してください。",
        "데스크톱에서 작업 설정을 확인하세요.",
        "Revisa la tarea en el escritorio.",
        "Confira a tarefa no computador.",
        "Проверьте параметры задачи на компьютере.",
        "راجع إعدادات المهمة على سطح المكتب.",
        "Masaüstünde görev ayarlarını kontrol edin.",
        "Kiểm tra tác vụ trên máy tính.",
        "Semak tetapan tugas pada komputer.",
    ])
}

pub(crate) fn invalid() -> &'static str {
    tr([
        "请选择不同的有效时间。",
        "請選擇不同的有效時間。",
        "Choose a different valid time.",
        "別の有効な時刻を選んでください。",
        "다른 유효한 시간을 선택하세요.",
        "Elige otra hora válida.",
        "Escolha outro horário válido.",
        "Выберите другое допустимое время.",
        "اختر وقتًا صالحًا آخر.",
        "Geçerli başka bir saat seçin.",
        "Chọn một giờ hợp lệ khác.",
        "Pilih masa sah yang lain.",
    ])
}

pub(crate) fn expires() -> &'static str {
    tr([
        "5 分钟内确认，修改将影响此任务的全部接收方。",
        "5 分鐘內確認，變更會影響此任務的所有接收者。",
        "Confirm within 5 minutes. Changes affect all recipients of this task.",
        "5 分以内に確定してください。全配信先に反映されます。",
        "5분 내에 확인하세요. 모든 수신자에게 적용됩니다.",
        "Confirma en 5 minutos. Afecta a todos los destinatarios.",
        "Confirme em 5 minutos. Afeta todos os destinatários.",
        "Подтвердите за 5 минут. Изменение касается всех получателей.",
        "أكّد خلال 5 دقائق. يشمل التغيير جميع المستلمين.",
        "5 dakika içinde onaylayın. Tüm alıcıları etkiler.",
        "Xác nhận trong 5 phút. Thay đổi áp dụng cho mọi người nhận.",
        "Sahkan dalam 5 minit. Perubahan menjejaskan semua penerima.",
    ])
}

pub(crate) fn ongoing() -> &'static str {
    tr([
        "当前执行不会中断。",
        "目前執行不會中斷。",
        "The current run will continue.",
        "実行中の処理は続行されます。",
        "현재 실행은 계속됩니다.",
        "La ejecución actual continuará.",
        "A execução atual continuará.",
        "Текущий запуск продолжится.",
        "سيستمر التشغيل الحالي.",
        "Mevcut çalışma devam eder.",
        "Lần chạy này vẫn tiếp tục.",
        "Tugas semasa akan diteruskan.",
    ])
}

pub(crate) fn unverified() -> &'static str {
    tr([
        "此会话没有可展示的成果摘要。",
        "此對話沒有可顯示的成果摘要。",
        "No result preview is available for this chat.",
        "このチャットで表示できる結果はありません。",
        "이 대화에서 볼 수 있는 결과가 없습니다.",
        "Sin vista previa para este chat.",
        "Sem prévia para este chat.",
        "Нет доступного результата для этого чата.",
        "لا تتوفر معاينة لهذه المحادثة.",
        "Bu sohbette önizleme yok.",
        "Không có bản xem trước cho cuộc trò chuyện này.",
        "Tiada pratonton untuk sembang ini.",
    ])
}

pub(crate) fn not_saved() -> &'static str {
    tr([
        "未保存，请重新打开任务。",
        "未儲存，請重新開啟任務。",
        "Not saved. Reopen the task.",
        "保存されませんでした。タスクを開き直してください。",
        "저장하지 못했습니다. 작업을 다시 여세요.",
        "No guardado. Vuelve a abrir la tarea.",
        "Não salvo. Reabra a tarefa.",
        "Не сохранено. Откройте задачу заново.",
        "لم يتم الحفظ. أعد فتح المهمة.",
        "Kaydedilmedi. Görevi tekrar açın.",
        "Chưa lưu. Hãy mở lại tác vụ.",
        "Tidak disimpan. Buka semula tugas.",
    ])
}

pub(crate) fn back() -> &'static str {
    tr([
        "返回",
        "返回",
        "Back",
        "戻る",
        "뒤로",
        "Volver",
        "Voltar",
        "Назад",
        "عودة",
        "Geri",
        "Quay lại",
        "Kembali",
    ])
}

pub(crate) fn weekdays() -> &'static str {
    tr([
        "周一至周五",
        "週一至週五",
        "Mon–Fri",
        "月〜金",
        "월~금",
        "Lun–vie",
        "Seg–sex",
        "Пн–Пт",
        "الاثنين – الجمعة",
        "Pzt–Cum",
        "Thứ Hai–Thứ Sáu",
        "Isn–Jum",
    ])
}

pub(crate) fn failed() -> &'static str {
    tr([
        "执行失败",
        "執行失敗",
        "Failed",
        "実行失敗",
        "실패",
        "Error",
        "Falhou",
        "Сбой",
        "فشل",
        "Başarısız",
        "Thất bại",
        "Gagal",
    ])
}

pub(crate) fn cancelled() -> &'static str {
    tr([
        "已取消",
        "已取消",
        "Cancelled",
        "キャンセル済み",
        "취소됨",
        "Cancelada",
        "Cancelada",
        "Отменено",
        "أُلغيت",
        "İptal edildi",
        "Đã hủy",
        "Dibatalkan",
    ])
}

pub(crate) fn skipped() -> &'static str {
    tr([
        "已跳过",
        "已略過",
        "Skipped",
        "スキップ済み",
        "건너뜀",
        "Omitida",
        "Ignorada",
        "Пропущено",
        "تم التخطي",
        "Atlandı",
        "Đã bỏ qua",
        "Dilangkau",
    ])
}

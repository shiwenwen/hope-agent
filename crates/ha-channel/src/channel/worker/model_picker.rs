//! IM navigation uses the full effective model list returned by the slash handler.
//! A selection binds the provider and model to this session, never to a row number.
use super::menu::{label, refresh, tr, Menu};
use super::slash::{pin_session_model, ChannelSlashOutcome};
use ha_core::slash_defs::types::ModelPickerItem;

const PER_PAGE: usize = 6;

pub(super) fn is_navigation(args: &str) -> bool {
    matches!(args.split_whitespace().next(), Some("page")) || args.starts_with('#')
}

fn key(session: &str, model: &ModelPickerItem) -> String {
    let mut hash = blake3::Hasher::new();
    for part in [session, &model.provider_id, &model.model_id] {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    format!("#{}", &hash.finalize().to_hex()[..10])
}

fn resolve<'a>(
    session: &str,
    models: &'a [ModelPickerItem],
    code: &str,
) -> Option<&'a ModelPickerItem> {
    let mut matches = models.iter().filter(|m| key(session, m) == code);
    let selected = matches.next()?;
    matches.next().is_none().then_some(selected)
}

// Keep both family and version when similar long identifiers only differ
// at the end. Use the friendly name unless two rows would look identical.
fn short_id(id: &str, width: usize) -> String {
    let clean = label(id, usize::MAX);
    let count = clean.chars().count();
    if count <= width {
        return clean;
    }
    let tail = width / 2;
    format!(
        "{}{}",
        label(&clean, width - tail),
        clean.chars().skip(count - tail).collect::<String>()
    )
}

fn title(m: &ModelPickerItem, models: &[ModelPickerItem]) -> String {
    let name = label(&m.model_name, 34);
    let service = label(&m.provider_name, 22);
    let mut use_id = name.is_empty();
    let mut use_service_id = service.is_empty();
    for other in models {
        if label(&other.provider_name, 22) == service && label(&other.model_name, 34) == name {
            use_service_id |= m.provider_id != other.provider_id;
            use_id |= m.provider_id == other.provider_id && m.model_id != other.model_id;
        }
    }
    format!(
        "{} · {}",
        if use_id {
            short_id(&m.model_id, 34)
        } else {
            name
        },
        if use_service_id {
            short_id(&m.provider_id, 22)
        } else {
            service
        }
    )
}

fn stale() -> Menu {
    Menu::new(format!("{} /model", refresh()), false)
}

fn page_menu(
    session: &str,
    models: &[ModelPickerItem],
    active: Option<usize>,
    args: &str,
    interactive: bool,
) -> Menu {
    let pages = models.len().div_ceil(PER_PAGE);
    let page = if args.is_empty() {
        active.unwrap_or(0) / PER_PAGE + 1
    } else {
        args.strip_prefix("page")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0)
    };
    if !(1..=pages).contains(&page) {
        return Menu::new(format!("{} /model page 1…{pages}", refresh()), false);
    }
    let heading = tr([
        "选择模型",
        "選擇模型",
        "Choose a model",
        "モデルを選択",
        "모델 선택",
        "Elegir modelo",
        "Escolher modelo",
        "Выберите модель",
        "اختر نموذجًا",
        "Model seçin",
        "Chọn mô hình",
        "Pilih model",
    ]);
    let mut body = format!("{heading} ({}) · {page}/{pages}", models.len());
    if let Some(current) = active.and_then(|i| models.get(i)) {
        body.push_str(&format!("\n✓ {}", title(current, models)));
    }
    if pages > 4 && interactive {
        let jump = tr([
            "跳页",
            "跳頁",
            "Go to page",
            "ページ移動",
            "페이지 이동",
            "Ir a la página",
            "Ir para a página",
            "Перейти к странице",
            "انتقل إلى الصفحة",
            "Sayfaya git",
            "Đến trang",
            "Pergi ke halaman",
        ]);
        body.push_str(&format!("\n{jump} · /model page N"));
    }
    let mut menu = Menu::new(body, interactive);
    let start = (page - 1) * PER_PAGE;
    for (i, model) in models.iter().enumerate().skip(start).take(PER_PAGE) {
        let mark = if active == Some(i) { "✓ " } else { "" };
        let name = format!("{mark}{}. {}", i + 1, title(model, models));
        menu.row([(name, format!("model {}", key(session, model)))]);
    }
    menu.page_links("model page", page, pages);
    menu
}

pub(super) async fn handle(
    session: &str,
    models: &[ModelPickerItem],
    active_provider: Option<&str>,
    active_model: Option<&str>,
    args: &str,
    interactive: bool,
) -> anyhow::Result<ChannelSlashOutcome> {
    if args.starts_with('#') {
        let Some(model) = resolve(session, models, args) else {
            return Ok(stale().reply());
        };
        pin_session_model(session, &model.provider_id, &model.model_id).await?;
        return Ok(Menu::new(format!("✓ {}", title(model, models)), false).reply());
    }
    let active = models.iter().position(|m| {
        Some(m.provider_id.as_str()) == active_provider && Some(m.model_id.as_str()) == active_model
    });
    Ok(page_menu(session, models, active, args, interactive).reply())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models() -> Vec<ModelPickerItem> {
        (1..=55)
            .map(|i| ModelPickerItem {
                provider_id: format!("provider-{i}"),
                provider_name: format!("P{i}"),
                model_id: "shared-id".repeat(30),
                model_name: "同名\n🔭".repeat(35),
                input_types: vec![],
            })
            .collect()
    }

    #[test]
    fn duplicate_labels_keep_distinguishing_versions_and_services() {
        let mut rows = models();
        rows[1].provider_id = rows[0].provider_id.clone();
        rows[1].provider_name = rows[0].provider_name.clone();
        rows[0].model_id.push_str("-v1");
        rows[1].model_id.push_str("-v2");
        let page = page_menu("s", &rows, None, "", true);
        assert!(
            page.buttons[0][0].text.contains("…") && page.buttons[0][0].text.contains("-v1 · P1")
        );
        assert!(page.buttons[1][0].text.contains("-v2 · P1"));
        rows[2].provider_name = rows[0].provider_name.clone();
        assert!(title(&rows[2], &rows).ends_with(" · provider-3"));
    }

    #[test]
    fn every_model_reachable_on_both_surfaces_including_active_last_page() {
        let rows = models();
        let last = page_menu("s", &rows, Some(54), "", true);
        assert!(last.content.contains("10/10"));
        assert!(last.buttons[0][0].text.starts_with("✓ 55."));
        let mut seen = 0;
        for page in 1..=10 {
            let args = format!("page {page}");
            let cards = page_menu("s", &rows, Some(54), &args, true);
            let text = page_menu("s", &rows, Some(54), &args, false);
            assert!(text.buttons.is_empty());
            for b in cards.buttons.iter().flatten() {
                let cb = b.callback_data.as_deref().unwrap();
                assert!(cb.len() <= 64 && b.text.chars().count() <= 75);
                assert!(!b.text.chars().any(char::is_control));
                assert!(text.content.contains(&format!("/{}", &cb[6..])));
                if let Some(code) = cb.strip_prefix("slash:model #") {
                    assert_eq!(
                        resolve("s", &rows, &format!("#{code}"))
                            .unwrap()
                            .provider_id,
                        rows[seen].provider_id
                    );
                    seen += 1;
                }
            }
        }
        assert_eq!(seen, rows.len());
    }

    #[test]
    fn stale_duplicate_and_foreign_choices_fail_closed() {
        let mut rows = models();
        let code = key("s", &rows[0]);
        rows.reverse();
        assert_eq!(
            resolve("s", &rows, &code).unwrap().provider_id,
            "provider-1"
        );
        assert!(resolve("another", &rows, &code).is_none());
        rows.push(rows[54].clone());
        assert!(resolve("s", &rows, &code).is_none());
        rows.truncate(54);
        assert!(resolve("s", &rows, &code).is_none());
        for invalid in [
            "page 0",
            "page 9999999999999999999999",
            "page 10 extra",
            "page",
        ] {
            assert!(page_menu("s", &rows, None, invalid, true)
                .buttons
                .is_empty());
        }
        assert!(!is_navigation("pageant"));
        assert!(!is_navigation("claude-3"));
    }
}

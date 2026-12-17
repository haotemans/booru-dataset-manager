//! No provider work is performed on the UI thread. In particular, reading the
//! board never opts into downloads, opens a listener or starts a daemon.
use super::{Dashboard, Page};
use bdm_infrastructure::agent::{jobs, AgentService, CatalogObserver};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::SystemTime,
};

#[derive(Clone, PartialEq)]
pub(super) struct Scope {
    pub catalog: PathBuf,
    pub project: PathBuf,
    pub library: PathBuf,
    pub identity: (u64, u64, SystemTime),
}

pub(super) enum Action {
    Observe,
    CreateDirectory,
    Start,
    Call(&'static str, Value),
}

impl Action {
    pub fn subscription(payload: Value) -> Self {
        Self::Call("download_subscription", payload)
    }
}

impl Scope {
    fn verify(&self) -> Result<(), String> {
        if !self.library.is_absolute()
            || !self.catalog.is_absolute()
            || !self.project.is_absolute()
            || CatalogObserver::file_identity(&self.catalog) != Some(self.identity)
        {
            return Err("图库文件已更换或路径不可用，请重新打开图库。".into());
        }
        Ok(())
    }

    fn service(&self, writes: bool) -> Result<AgentService, String> {
        self.verify()?;
        let service = AgentService::open(&self.catalog, &self.project, &self.library, writes)
            .map_err(|_| "请检查图库目录和数据库权限。")?;
        self.verify()?;
        Ok(service)
    }

    pub fn run(&self, page: Page, action: Action) -> Result<(Dashboard, Option<String>), String> {
        self.verify()?;
        if matches!(action, Action::CreateDirectory) {
            std::fs::create_dir_all(&self.library).map_err(|_| "无法建立图库目录。")?;
        }
        if !self.library.is_dir() {
            if matches!(action, Action::Observe) {
                return Ok((
                    Dashboard {
                        needs_directory: true,
                        ..Default::default()
                    },
                    None,
                ));
            }
            return Err("图库目录不可用。".into());
        }
        let service = self.service(matches!(action, Action::Call(..)))?;
        let notice = match action {
            Action::Observe => None,
            Action::CreateDirectory => Some("目录已就绪，未创建下载任务。".into()),
            Action::Start => {
                self.spawn()?;
                Some("已请求启动定时服务，请核对服务状态。".into())
            }
            Action::Call(operation, input) => {
                let reply = service.execute(operation, input);
                if reply.is_error {
                    return Err(crate::agent_board::reply_error(&reply));
                }
                let data = reply.metadata;
                Some(match operation {
                    "download_query_submit" | "download_submit" => format!(
                        "已提交下载 #{}。完成后在下方明确启用订阅。",
                        data["download_id"]
                    ),
                    "daemon_stop" => "已提交停止请求，请等待当前工作结束。".to_owned(),
                    _ if data["due"].is_array() => {
                        "已设为到期，等待启用定时调度的后台服务领取。".to_owned()
                    }
                    _ => "操作已保存。".to_owned(),
                })
            }
        };
        self.verify()?;
        let reply = service.execute(
            "download_subscription",
            json!({
                "action":"dashboard","after_id":page.after,"before_download_id":page.before
            }),
        );
        if reply.is_error {
            return Err("无法同步订阅，操作结果未确认，请刷新后再试。".into());
        }
        let dashboard =
            serde_json::from_value(reply.metadata).map_err(|_| "订阅记录格式异常，请检查版本。")?;
        Ok((dashboard, notice))
    }

    fn spawn(&self) -> Result<(), String> {
        self.verify()?;
        // Re-exec exactly this trusted binary; never look up a sibling, shell
        // command or executable named in a catalog/imported document.
        let executable = std::env::current_exe().map_err(|_| "找不到当前程序。")?;
        let mut child = Command::new(executable)
            .args([
                "--subscription-worker",
                "--allow-writes",
                "--enable-refresh-schedules",
            ])
            .arg(&self.catalog)
            .arg(&self.library)
            .arg(serde_json::to_string(&self.identity).map_err(|_| "不支持此图库标识。")?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "无法启动定时服务。")?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

/// Only entered by an explicit command, never from startup or saved settings.
/// Use the normal catalog lock, head validation and schedule binding.
pub(crate) fn run_daemon(args: &[String]) -> Result<(), String> {
    let [_, worker, allow, enable, catalog, library, identity] = args else {
        return Err("Invalid subscription worker arguments".into());
    };
    if worker != "--subscription-worker"
        || allow != "--allow-writes"
        || enable != "--enable-refresh-schedules"
    {
        return Err("Explicit daemon and schedule permissions required".into());
    }
    let scope = Scope {
        catalog: catalog.into(),
        project: crate::paths::project_root(),
        library: library.into(),
        identity: serde_json::from_str(identity).map_err(|_| "Invalid catalog identity")?,
    };
    let service = scope.service(true)?;
    jobs::serve_daemon_with_refresh_schedules(service, true)
        .map_err(|_| "Subscription daemon stopped".into())
}

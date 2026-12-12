//! Independent, read-only aesthetic screening; does not write annotations.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path, time::Duration};

const ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";
const MAX_IMAGE: u64 = 12 * 1024 * 1024;
pub const MODEL: &str = "gemini-decision-1";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decision {
    pub score: f64,
    pub passes_probability: f64,
}

impl Decision {
    pub fn passes(self, minimum: f64) -> bool {
        self.score >= minimum && self.passes_probability >= 0.75
    }
}

pub struct Client {
    http: reqwest::blocking::Client,
    key: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScreenError {
    Local(&'static str),
    Service(&'static str),
}

impl Client {
    pub fn new(key: String) -> Result<Self, &'static str> {
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "无法初始化美学分析客户端")?;
        Ok(Self { http, key })
    }

    pub fn screen(&self, path: &Path, sha256: &str) -> Result<Decision, ScreenError> {
        let payload = image_payload(path, sha256).map_err(ScreenError::Local)?;
        let response = self
            .http
            .post(ENDPOINT)
            .header("x-goog-api-key", self.key.as_str())
            .json(&payload)
            .send()
            .map_err(|_| ScreenError::Service("Gemini 美学请求失败或超时"))?;
        if !response.status().is_success() {
            return Err(ScreenError::Service(match response.status().as_u16() {
                401 | 403 => "Gemini 未授权，请检查 GEMINI_API_KEY",
                429 => "Gemini 已限流或额度不足",
                _ => "Gemini 美学服务返回错误",
            }));
        }
        let value: Value = response
            .json()
            .map_err(|_| ScreenError::Service("Gemini 美学响应格式无效"))?;
        parse(&value).ok_or(ScreenError::Service("Gemini 美学响应缺少有效评分"))
    }
}

fn image_payload(path: &Path, sha256: &str) -> Result<Value, &'static str> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_IMAGE + 1).read_to_end(&mut bytes))
        .map_err(|_| "无法读取原图")?;
    if bytes.len() as u64 > MAX_IMAGE {
        return Err("原图超过 12 MiB");
    }
    if format!("{:x}", Sha256::digest(&bytes)) != sha256 {
        return Err("原图已变化，请重新检查");
    }
    let mime = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => "image/png",
        Ok(image::ImageFormat::Jpeg) => "image/jpeg",
        Ok(image::ImageFormat::WebP) => "image/webp",
        _ => return Err("暂仅支持 PNG、JPEG、WebP"),
    };
    Ok(request_body(mime, &STANDARD.encode(bytes)))
}

fn request_body(mime: &str, encoded: &str) -> Value {
    json!({
        "model": MODEL,
        "input": [{"type": "image", "mime_type": mime, "data": encoded}],
        "questions": {
            "aesthetics": {
                "type": "score",
                "instructions": "Judge the illustration's composition, color, clarity and intentional finish. Respect intentional simplicity and pixel art.",
                "criteria": [
                    "Visually impaired or unreadable.",
                    "Major compositional or rendering problems.",
                    "Adequate but with clear visual distractions.",
                    "Coherent composition and intentional finish.",
                    "Exceptional visual clarity, composition and finish."
                ]
            },
            "suitable": {
                "type": "noul",
                "instructions": "Does this image meet a reasonable aesthetic baseline for an illustration training set?",
                "criteria": {
                    "true_description": "Clear intentional composition and finish without dominant visual defects; simple styles can pass.",
                    "false_description": "Serious framing, readability or rendering defects materially reduce usefulness."
                }
            }
        }
    })
}

fn parse(value: &Value) -> Option<Decision> {
    let score = &value["answers"]["aesthetics"];
    let suitable = &value["answers"]["suitable"];
    if score["type"].as_str()? != "score" || suitable["type"].as_str()? != "noul" {
        return None;
    }
    let value = score["score"].as_f64()?;
    let probability = suitable["noul"].as_f64()?;
    if !(0.0..=4.0).contains(&value) || !(0.0..=1.0).contains(&probability) {
        return None;
    }
    Some(Decision {
        score: value * 2.5,
        passes_probability: probability,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_image_contract_and_fail_closed_parser() {
        let request = request_body("image/png", "aW1hZ2U=");
        assert_eq!(request["model"], MODEL);
        assert_eq!(request["input"][0]["data"], "aW1hZ2U=");
        assert_eq!(request["questions"]["suitable"]["type"], "noul");
        let mut response = json!({"answers": {
            "aesthetics": {"type": "score", "score": 3.2},
            "suitable": {"type": "noul", "noul": 0.8}
        }});
        let result = parse(&response).unwrap();
        assert_eq!(result.score, 8.0);
        assert!(result.passes(8.0));
        assert!(!result.passes(8.1));
        response["answers"]["suitable"]["noul"] = json!(0.72);
        assert!(!parse(&response).unwrap().passes(7.0));
        response["answers"]["suitable"]["noul"] = json!(null);
        assert!(parse(&response).is_none());
        response["answers"]["suitable"]["noul"] = json!(0.9);
        response["answers"]["aesthetics"]["score"] = json!(5);
        assert!(parse(&response).is_none());
    }

    #[test]
    fn changed_file_is_rejected_before_any_api_request() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"changed").unwrap();
        assert_eq!(
            image_payload(file.path(), "stale").unwrap_err(),
            "原图已变化，请重新检查"
        );
    }
}

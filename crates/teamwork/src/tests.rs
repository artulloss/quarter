use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

const T0: Millis = 1_796_306_700_000; // 2026-12-03T14:05:00Z

fn entry() -> TimeEntry {
    TimeEntry {
        task_id: "555".into(),
        project_id: "10".into(),
        started_at: T0,
        minutes: 75,
        description: "Client call".into(),
        billable: true,
    }
}

// ---- Pure mapping ---------------------------------------------------------------

#[test]
fn site_normalization() {
    let n = |s| normalize_site(s);
    assert_eq!(n("acme").as_deref(), Some("https://acme.teamwork.com"));
    assert_eq!(n(" Acme.teamwork.com ").as_deref(), Some("https://acme.teamwork.com"));
    assert_eq!(
        n("https://acme.eu.teamwork.com/app/home").as_deref(),
        Some("https://acme.eu.teamwork.com")
    );
    assert_eq!(n("http://pm.example.com/").as_deref(), Some("https://pm.example.com"));
    assert_eq!(n("acme/projects?x=1").as_deref(), Some("https://acme.teamwork.com"));
    for bad in ["", "   ", "https://", "acme corp", "-acme", "ácme"] {
        assert_eq!(n(bad), None, "{bad:?}");
    }
}

#[test]
fn web_urls_point_at_the_site() {
    let p = TeamworkProvider::new("acme.eu", "key").unwrap();
    assert_eq!(p.task_url("555").as_deref(), Some("https://acme.eu/app/tasks/555"));
    assert_eq!(p.project_url("10").as_deref(), Some("https://acme.eu/app/projects/10"));
    let p = TeamworkProvider::new("acme", "key").unwrap();
    assert_eq!(p.task_url("1").as_deref(), Some("https://acme.teamwork.com/app/tasks/1"));
}

#[test]
fn status_codes_map_to_provider_errors() {
    assert!(classify(200, None, r#"{"a":1}"#).is_ok());
    assert_eq!(classify(204, None, "").unwrap(), Value::Null);
    assert!(matches!(classify(401, None, ""), Err(ProviderError::Auth(_))));
    assert_eq!(
        classify(429, Some(7), ""),
        Err(ProviderError::RateLimited { retry_after_ms: 7000 })
    );
    assert_eq!(classify(429, None, ""), Err(ProviderError::RateLimited { retry_after_ms: 60_000 }));
    let rejected = classify(422, None, r#"{"errors":[{"title":"Bad","detail":"Task is locked"}]}"#);
    assert_eq!(rejected, Err(ProviderError::Rejected("HTTP 422: Task is locked".into())));
    assert!(
        matches!(classify(403, None, r#"{"MESSAGE":"No access"}"#), Err(ProviderError::Rejected(m)) if m.ends_with("No access"))
    );
    let server = classify(502, None, "<html>bad gateway</html>").unwrap_err();
    assert!(server.maybe_applied());
    assert!(matches!(classify(200, None, "<html>"), Err(ProviderError::Server(_))));
}

#[test]
fn parses_me() {
    let body = json!({"person": {"id": 42, "firstName": "Ada", "lastName": "Lovelace"}});
    assert_eq!(
        parse_me(&body),
        Some(Identity { user_id: "42".into(), name: "Ada Lovelace".into() })
    );
    assert_eq!(parse_me(&json!({})), None);
}

#[test]
fn parses_projects_with_company_names() {
    let body = json!({
        "projects": [
            {"id": 10, "name": "Website", "companyId": 7},
            {"id": 11, "name": "Internal", "company": {"id": 8, "type": "companies"}},
            {"id": 12, "name": "No client"},
            {"name": "missing id"}
        ],
        "included": {"companies": {"7": {"id": 7, "name": "Acme"}, "8": {"id": 8, "name": "Us"}}},
        "meta": {"page": {"hasMore": false}}
    });
    let p = parse_projects(&body);
    assert_eq!(p.len(), 3);
    assert_eq!(
        (p[0].id.as_str(), p[0].name.as_str(), p[0].client.as_str()),
        ("10", "Website", "Acme")
    );
    assert_eq!(p[1].client, "Us");
    assert_eq!(p[2].client, "");
}

#[test]
fn parses_tasks_resolving_project_through_tasklist() {
    let body = json!({
        "tasks": [
            {"id": 555, "name": "Design hero", "tasklistId": 90},
            {"id": 556, "name": "Unknown list", "tasklistId": 99}
        ],
        "included": {"tasklists": {"90": {"id": 90, "projectId": 10}}}
    });
    let t = parse_tasks(&body, true);
    assert_eq!(
        t[0],
        RemoteTask {
            id: "555".into(),
            project_id: "10".into(),
            name: "Design hero".into(),
            mine: true,
            billable: None,
        }
    );
    assert_eq!(t[1].project_id, "", "unknown list → no project; storage skips it");
}

#[test]
fn task_billable_default_prefers_the_task_list() {
    let body = json!({
        "tasks": [
            {"id": 1, "name": "List says no", "tasklistId": 90},
            {"id": 2, "name": "Project says no", "tasklistId": 91},
            {"id": 3, "name": "Nothing known", "tasklistId": 92}
        ],
        "included": {
            "tasklists": {
                "90": {"id": 90, "projectId": 10, "isBillable": false},
                "91": {"id": 91, "projectId": 11, "isBillable": null},
                "92": {"id": 92, "projectId": 12}
            },
            "projects": {
                "10": {"id": 10, "isBillable": true},
                "11": {"id": 11, "isBillable": false}
            }
        }
    });
    let b: Vec<_> = parse_tasks(&body, false).into_iter().map(|t| t.billable).collect();
    assert_eq!(b, [Some(false), Some(false), None]);
}

#[test]
fn tasklist_choice_prefers_general_lists() {
    let l = |v: &[(&str, &str)]| {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>()
    };
    assert_eq!(
        choose_tasklist(&l(&[("1", "Bugs"), ("2", " General Tasks ")])).as_deref(),
        Some("2")
    );
    assert_eq!(choose_tasklist(&l(&[("1", "Bugs"), ("2", "Design")])).as_deref(), Some("1"));
    assert_eq!(choose_tasklist(&[]), None);
}

#[test]
fn timelog_body_uses_utc_and_splits_hours() {
    let body = timelog_body(&entry(), "42");
    let t = &body["timelog"];
    assert_eq!(t["date"], "2026-12-03");
    assert_eq!(t["time"], "14:05:00");
    assert_eq!(t["isUtc"], true);
    assert_eq!((t["hours"].as_i64(), t["minutes"].as_i64()), (Some(1), Some(15)));
    assert_eq!((t["taskId"].as_i64(), t["userId"].as_i64()), (Some(555), Some(42)));
    assert_eq!(t["description"], "Client call");
    assert!(body["tags"].as_array().unwrap().is_empty());
}

#[test]
fn matches_existing_timelog_by_task_minutes_and_start() {
    let body = |minutes: i64, at: &str, task: i64| json!({"timelogs": [{"id": 9001, "taskId": task, "minutes": minutes, "timeLogged": at}]});
    let e = entry();
    assert_eq!(match_timelog(&body(75, "2026-12-03T14:05:00Z", 555), &e).as_deref(), Some("9001"));
    assert_eq!(
        match_timelog(&body(75, "2026-12-03T09:05:00-05:00", 555), &e).as_deref(),
        Some("9001")
    );
    assert_eq!(
        match_timelog(&body(60, "2026-12-03T14:05:00Z", 555), &e),
        None,
        "different duration"
    );
    assert_eq!(match_timelog(&body(75, "2026-12-03T15:05:00Z", 555), &e), None, "different start");
    assert_eq!(match_timelog(&body(75, "2026-12-03T14:05:00Z", 556), &e), None, "different task");
}

#[test]
fn utc_parsing() {
    assert_eq!(parse_utc("2026-12-03T14:05:00Z"), Some(T0));
    assert_eq!(parse_utc("2026-12-03T14:05Z"), Some(T0));
    assert_eq!(parse_utc("2026-12-03T14:05:00.000Z"), Some(T0));
    assert_eq!(parse_utc("2026-12-04T01:05:00+11:00"), Some(T0));
    assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_utc("2000-02-29T00:00:00Z"), Some(951_782_400_000));
    assert_eq!(parse_utc("yesterday"), None);
}

#[test]
fn base64_matches_rfc4648_vectors() {
    for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")]
    {
        assert_eq!(base64(i.as_bytes()), o);
    }
}

// ---- Over HTTP against a scripted local server ---------------------------------

struct Req {
    method: String,
    path: String,
    auth: String,
    body: String,
}

type Log = Arc<Mutex<Vec<Req>>>;

/// Serves canned responses: `route(method, path) -> (status, body)`.
fn serve(route: impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let log2 = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let (mut auth, mut len) = (String::new(), 0usize);
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                let (k, v) = h.split_once(':').unwrap();
                match k.to_ascii_lowercase().as_str() {
                    "authorization" => auth = v.trim().to_string(),
                    "content-length" => len = v.trim().parse().unwrap(),
                    _ => {}
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let (status, resp) = route(&method, &path);
            log2.lock().unwrap().push(Req {
                method,
                path,
                auth,
                body: String::from_utf8(body).unwrap(),
            });
            let mut s = stream;
            let _ = write!(
                s,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                resp.len()
            );
        }
    });
    (base, log)
}

fn provider(base: &str) -> TeamworkProvider {
    let mut p = TeamworkProvider::new("acme", "secret-key").unwrap();
    p.base = base.to_string();
    p
}

fn me_route(path: &str) -> Option<(u16, String)> {
    path.starts_with("/projects/api/v3/me.json").then(|| {
        (200, json!({"person": {"id": 42, "firstName": "Ada", "lastName": "L"}}).to_string())
    })
}

#[test]
fn sends_basic_auth_and_follows_pages() {
    let (base, log) = serve(|_, path| {
        let page2 = path.contains("page=2&");
        let body = json!({
            "projects": [{"id": if page2 { 2 } else { 1 }, "name": "P", "companyId": 7}],
            "included": {"companies": {"7": {"id": 7, "name": "Acme"}}},
            "meta": {"page": {"hasMore": !page2}}
        });
        (200, body.to_string())
    });
    let projects = provider(&base).projects().unwrap();
    assert_eq!(projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["1", "2"]);
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].auth, format!("Basic {}", base64(b"secret-key:x")));
    assert!(log[0].path.contains("pageSize=500") && log[0].path.contains("include=companies"));
}

#[test]
fn project_tasks_mark_mine_with_a_filtered_request() {
    let (base, _log) = serve(|_, path| {
        if let Some(r) = me_route(path) {
            return r;
        }
        let only_mine = path.contains("responsiblePartyIds=42");
        let mut tasks = vec![json!({"id": 1, "name": "Mine", "tasklistId": 90})];
        if !only_mine {
            tasks.push(json!({"id": 2, "name": "Theirs", "tasklistId": 90}));
        }
        let body =
            json!({"tasks": tasks, "included": {"tasklists": {"90": {"id": 90, "projectId": 10}}}});
        (200, body.to_string())
    });
    let tasks = provider(&base).project_tasks("10").unwrap();
    assert_eq!(
        tasks.iter().map(|t| (t.id.as_str(), t.mine)).collect::<Vec<_>>(),
        [("1", true), ("2", false)]
    );
}

#[test]
fn create_task_creates_a_tasklist_when_the_project_has_none() {
    let (base, log) = serve(|method, path| {
        if let Some(r) = me_route(path) {
            return r;
        }
        match (method, path.split('?').next().unwrap()) {
            ("GET", "/projects/api/v3/projects/10/tasklists.json") => {
                (200, json!({"tasklists": []}).to_string())
            }
            ("POST", "/projects/10/tasklists.json") => {
                (201, json!({"TASKLISTID": "77", "STATUS": "OK"}).to_string())
            }
            ("POST", "/projects/api/v3/tasklists/77/tasks.json") => (
                201,
                json!({"task": {"id": 999, "name": "New"}, "affected": {"taskIds": [999]}})
                    .to_string(),
            ),
            _ => (404, "{}".into()),
        }
    });
    let p = provider(&base);
    let task = p.create_task("10", "New").unwrap();
    assert_eq!((task.id.as_str(), task.project_id.as_str(), task.mine), ("999", "10", true));
    // The chosen list is cached: a second task skips the list lookup.
    p.create_task("10", "Another").unwrap();
    let log = log.lock().unwrap();
    let post = log.iter().find(|r| r.path.contains("/tasklists/77/")).unwrap();
    let posted: Value = serde_json::from_str(&post.body).unwrap();
    assert_eq!(posted["task"]["tasklistId"], 77);
    assert_eq!(posted["task"]["assignees"]["userIds"][0], 42);
    assert_eq!(
        log.iter().filter(|r| r.method == "GET" && r.path.contains("tasklists.json")).count(),
        1
    );
}

#[test]
fn log_time_posts_to_the_task_and_returns_the_entry_id() {
    let (base, log) = serve(|method, path| {
        if let Some(r) = me_route(path) {
            return r;
        }
        match method {
            "POST" => (201, json!({"timelog": {"id": 31337}, "included": {}}).to_string()),
            _ => {
                let log = json!({"id": 31337, "taskId": 555, "minutes": 75, "timeLogged": "2026-12-03T14:05:00Z"});
                (200, json!({"timelogs": [log]}).to_string())
            }
        }
    });
    let p = provider(&base);
    assert_eq!(p.log_time(&entry()).unwrap(), "31337");
    assert_eq!(p.find_logged_time(&entry()).unwrap().as_deref(), Some("31337"));
    let log = log.lock().unwrap();
    let post = log.iter().find(|r| r.method == "POST").unwrap();
    assert_eq!(post.path, "/projects/api/v3/tasks/555/time.json");
    let get = log.iter().rfind(|r| r.method == "GET").unwrap();
    assert!(get.path.contains("taskIds=555"));
    assert!(get.path.contains("startDate=2026-12-02") && get.path.contains("endDate=2026-12-04"));
}

#[test]
fn update_time_puts_the_new_values_on_the_existing_entry() {
    let (base, log) = serve(|method, path| {
        if let Some(r) = me_route(path) {
            return r;
        }
        match (method, path) {
            ("PUT", "/projects/api/v3/time/31337.json") => {
                (200, json!({"timelog": {"id": 31337}}).to_string())
            }
            _ => (404, json!({"errors": [{"detail": "Not found"}]}).to_string()),
        }
    });
    let p = provider(&base);
    let mut e = entry();
    e.minutes = 90;
    e.description = "Revised".into();
    p.update_time("31337", &e).unwrap();
    {
        let log = log.lock().unwrap();
        let put = log.iter().find(|r| r.method == "PUT").unwrap();
        let body: Value = serde_json::from_str(&put.body).unwrap();
        assert_eq!(body["timelog"]["hours"], 1);
        assert_eq!(body["timelog"]["minutes"], 30);
        assert_eq!(body["timelog"]["description"], "Revised");
        assert!(log.iter().all(|r| r.method != "POST"), "never logs a new entry");
    }
    // An entry deleted in Teamwork is a rejection, not something to retry.
    assert!(matches!(p.update_time("999", &e), Err(ProviderError::Rejected(_))));
}

#[test]
fn delete_time_deletes_and_treats_missing_as_deleted() {
    let (base, log) = serve(|method, path| match (method, path) {
        ("DELETE", "/projects/api/v3/time/31337.json") => (204, String::new()),
        ("DELETE", "/projects/api/v3/time/404.json") => {
            (404, json!({"errors": [{"detail": "Not found"}]}).to_string())
        }
        _ => (409, json!({"errors": [{"detail": "Time has been invoiced"}]}).to_string()),
    });
    let p = provider(&base);
    p.delete_time("31337").unwrap();
    p.delete_time("404").unwrap();
    let invoiced = p.delete_time("7").unwrap_err();
    assert!(matches!(&invoiced, ProviderError::Rejected(m) if m.contains("invoiced")));
    assert!(log.lock().unwrap().iter().all(|r| r.method == "DELETE"));
}

#[test]
fn unreachable_server_is_a_network_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let err = provider(&base).projects().unwrap_err();
    assert!(matches!(err, ProviderError::Network(_)), "{err:?}");
    assert!(err.maybe_applied());
}

#[test]
fn comment_bodies_and_parsing() {
    let body = comment_body("Done", &["tf_a".into(), "tf_b".into()]);
    assert_eq!(body["comment"]["pendingFileAttachments"], "tf_a,tf_b");
    assert_eq!(body["comment"]["content-type"], "TEXT");
    let attach = attach_body(&["tf_a".into(), "tf_b".into()]);
    assert_eq!(attach["task"]["removeOtherFiles"], false);
    assert_eq!(attach["task"]["pendingFileAttachmentsCategoryIds"], "0,0");

    let page = json!({
        "comments": [
            {"id": 2, "body": "", "htmlBody": "<p>Second &amp; last</p><ul><li>a</li></ul>",
             "postedByUserId": 7, "postedDateTime": "2026-12-03T15:00:00Z", "fileIds": [5]},
            {"id": 1, "body": "First", "postedByUserId": 8, "postedDateTime": "2026-12-03T14:05:00Z"},
            {"id": 3, "body": "gone", "deleted": true},
        ],
        "included": {
            "users": {"7": {"firstName": "Ada", "lastName": "L"}},
            "files": {"5": {"id": 5, "originalName": "shot.png"}},
        }
    });
    let comments = parse_comments(&page);
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0].body, "Second & last\n• a");
    assert_eq!(
        (comments[0].author.as_str(), comments[0].files.clone()),
        ("Ada L", vec!["shot.png".to_string()])
    );
    assert_eq!(comments[1].posted_at, T0);
    assert_eq!(comments[1].author, "");
}

#[test]
fn post_comment_uploads_files_then_posts_and_complete_uses_put() {
    let base_cell: Arc<Mutex<String>> = Arc::default();
    let bc = base_cell.clone();
    let (base, log) = serve(move |method, path| match (method, path.split('?').next().unwrap()) {
        ("GET", "/projects/api/v1/pendingfiles/presignedurl.json") => (
            200,
            json!({"ref": "tf_1", "url": format!("{}/s3/upload", bc.lock().unwrap())}).to_string(),
        ),
        ("PUT", "/s3/upload") => (200, String::new()),
        ("POST", "/tasks/555/comments.json") => (201, json!({"id": "10001"}).to_string()),
        ("PUT", "/tasks/555/complete.json") => (200, json!({"STATUS": "OK"}).to_string()),
        _ => (404, "{}".into()),
    });
    *base_cell.lock().unwrap() = base.clone();
    let p = provider(&base);
    let file = Attachment { name: "notes v1.txt".into(), bytes: b"hello".to_vec() };
    assert_eq!(p.post_comment("555", "Done", &[file]).unwrap(), "10001");
    p.complete_task("555").unwrap();
    let log = log.lock().unwrap();
    assert!(log[0].path.contains("fileName=notes%20v1.txt&fileSize=5"));
    assert_eq!(
        (log[1].method.as_str(), log[1].body.as_str(), log[1].auth.as_str()),
        ("PUT", "hello", "")
    );
    let posted: Value = serde_json::from_str(&log[2].body).unwrap();
    assert_eq!(posted["comment"]["pendingFileAttachments"], "tf_1");
    assert_eq!((log[3].method.as_str(), log[3].path.as_str()), ("PUT", "/tasks/555/complete.json"));
}

#[test]
fn full_task_body_carries_description_and_files() {
    let task = NewTask {
        project_id: "10".into(),
        tasklist_id: Some("77".into()),
        name: "Fix header".into(),
        description: "From email".into(),
        attachments: Vec::new(),
        due_date: Some("2026-12-15".into()),
        estimate_minutes: Some(90),
    };
    let b = full_task_body(&task, "77", "42", &["tf_9".into()]);
    assert_eq!(b["task"]["description"], "From email");
    assert_eq!(
        (b["task"]["dueAt"].as_str(), b["task"]["estimateMinutes"].as_u64()),
        (Some("2026-12-15"), Some(90))
    );
    assert_eq!(b["attachments"]["pendingFiles"][0]["reference"], "tf_9");
    let plain =
        NewTask { description: String::new(), due_date: None, estimate_minutes: None, ..task };
    let plain = full_task_body(&plain, "77", "42", &[]);
    assert!(plain["task"].get("description").is_none() && plain.get("attachments").is_none());
    assert!(plain["task"].get("dueAt").is_none() && plain["task"].get("estimateMinutes").is_none());
}

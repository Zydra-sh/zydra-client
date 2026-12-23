//! The slots (ZPKM v2 spec 5): Model, Memory, Knowledge and Tools, each
//! filled by a running recipe that provides it. The desktop's recipe
//! runner lists those in `providers.json` beside every desktop's agentd
//! folder; the choices live in this desktop's folder (`slots.json`);
//! nothing syncs. A session gets the chosen providers' MCP servers at
//! `session/new`, when its adapter takes HTTP MCP servers. Knowledge has a
//! built-in provider besides: the notes folder (`~/notes`), served over
//! stdio by `zydra agentd notes` (`notes`), which every adapter takes. A
//! chosen Model (an OpenAI-style API such as Ollama's, llama.cpp's or
//! TabbyAPI's for ExLlama) makes new sessions run OpenCode (`opencode acp`)
//! on it.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use zydra_agent_ui::wire::{Provider, Slots};

/// The runner's list of providing recipes, beside the desktops' folders.
const PROVIDERS: &str = "providers.json";
/// This desktop's choices.
const CHOICES: &str = "slots.json";
/// Recipes in the list, at most.
const MAX_PROVIDERS: usize = 64;
/// The built-in Knowledge provider's recipe id and protocol, which no
/// running recipe can take.
const NOTES: &str = "notes";

fn notes_provider() -> Provider {
    Provider { recipe: NOTES.into(), name: "Notes (~/notes)".into(), slot: "knowledge".into(), url: String::new(), protocol: NOTES.into() }
}

/// Where this desktop keeps its slots and reads the providers.
#[derive(Clone, Debug)]
pub struct SlotStore {
    /// `~/.local/state/zydra/agentd/NAME`.
    dir: PathBuf,
}

impl SlotStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The providing recipes running now: only well-formed entries for a
    /// known slot and protocol that answer on this machine; then the
    /// built-in notes.
    pub fn providers(&self) -> Vec<Provider> {
        let listed: Vec<Provider> = self.dir.parent().and_then(|parent| std::fs::read(parent.join(PROVIDERS)).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        listed.into_iter().filter(|provider| valid(provider) && provider.recipe != NOTES).take(MAX_PROVIDERS).chain([notes_provider()]).collect()
    }

    pub fn load(&self) -> Slots {
        std::fs::read(self.dir.join(CHOICES)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn save(&self, slots: &Slots) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let temporary = self.dir.join("slots.json.new");
        std::fs::write(&temporary, serde_json::to_vec(slots).map_err(std::io::Error::other)?)?;
        std::fs::rename(temporary, self.dir.join(CHOICES))
    }
}

fn valid(provider: &Provider) -> bool {
    let local = ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"].iter().any(|prefix| provider.url.starts_with(prefix));
    let plain = |text: &str, max: usize| !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control);
    matches!(provider.slot.as_str(), "model" | "memory" | "knowledge" | "tools")
        && matches!(provider.protocol.as_str(), "mcp-http" | "openai")
        && local
        && plain(&provider.url, 512)
        && plain(&provider.recipe, 64)
        && plain(&provider.name, 128)
}

/// The MCP servers the chosen slots add to a session: each chosen recipe
/// that runs now and provides that slot over MCP, named by its id, and the
/// built-in notes as `EXE agentd notes --dir HOME/notes` over stdio.
pub fn servers(slots: &Slots, providers: &[Provider], exe: &Path, home: &Path) -> Vec<Value> {
    let chosen = slots.memory.iter().map(|recipe| ("memory", recipe)).chain(slots.knowledge.iter().map(|recipe| ("knowledge", recipe))).chain(slots.tools.iter().map(|recipe| ("tools", recipe)));
    let mut servers: Vec<Value> = Vec::new();
    for (slot, recipe) in chosen {
        let Some(provider) = providers.iter().find(|provider| provider.slot == slot && &provider.recipe == recipe && matches!(provider.protocol.as_str(), "mcp-http" | NOTES)) else { continue };
        if servers.iter().any(|server| server["name"] == provider.recipe.as_str()) {
            continue;
        }
        servers.push(if provider.protocol == NOTES {
            json!({"name": provider.recipe, "command": exe.to_string_lossy(), "args": ["agentd", "notes", "--dir", home.join("notes").to_string_lossy()], "env": []})
        } else {
            json!({"type": "http", "name": provider.recipe, "url": provider.url, "headers": []})
        });
    }
    servers
}

/// The model the Model slot uses: the chosen recipe while it runs and
/// serves an OpenAI-style API.
pub fn model_provider<'a>(slots: &Slots, providers: &'a [Provider]) -> Option<&'a Provider> {
    let chosen = slots.model.as_deref()?;
    providers.iter().find(|provider| provider.slot == "model" && provider.recipe == chosen && provider.protocol == "openai")
}

/// The memory the Memory slot uses: the chosen recipe while it runs and
/// serves MCP.
pub fn memory_provider<'a>(slots: &Slots, providers: &'a [Provider]) -> Option<&'a Provider> {
    let chosen = slots.memory.as_deref()?;
    providers.iter().find(|provider| provider.slot == "memory" && provider.recipe == chosen && provider.protocol == "mcp-http")
}

/// Hermes' own folder for the Model slot (`HERMES_HOME`), apart from the
/// user's `~/.hermes`: its `config.yaml` names `provider`'s API as a custom
/// OpenAI-compatible endpoint with `model` as the model. JSON is YAML, so
/// it is written as JSON; rewritten at each start.
pub fn hermes_home(home: &std::path::Path, provider: &Provider, model: &str) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(home)?;
    let config = json!({"model": {"provider": "custom", "base_url": provider.url, "default": model}});
    let temporary = home.join("config.yaml.new");
    std::fs::write(&temporary, serde_json::to_vec_pretty(&config).map_err(std::io::Error::other)?)?;
    std::fs::rename(temporary, home.join("config.yaml"))
}

/// The first model the OpenAI-style API at `url` (on this machine, as
/// `valid` checked) lists: `GET URL/models`, two seconds at most.
pub fn first_model(url: &str) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::net::ToSocketAddrs;
    let rest = url.strip_prefix("http://").ok_or("not an http:// address")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let address = authority.to_socket_addrs().map_err(|error| error.to_string())?.next().ok_or("no address")?;
    let timeout = std::time::Duration::from_secs(2);
    let mut stream = std::net::TcpStream::connect_timeout(&address, timeout).map_err(|error| error.to_string())?;
    stream.set_read_timeout(Some(timeout)).and_then(|()| stream.set_write_timeout(Some(timeout))).map_err(|error| error.to_string())?;
    let path = format!("/{}/models", path.trim_end_matches('/')).replace("//", "/");
    // One write: a request in pieces can reach a server that answers
    // after its first read and closes with the rest unread, which resets
    // the connection under its answer.
    let request = format!("GET {path} HTTP/1.0\r\nHost: {authority}\r\nAccept: application/json\r\n\r\n");
    stream.write_all(request.as_bytes()).map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream.take(1 << 20).read_to_end(&mut response).map_err(|error| error.to_string())?;
    let at = response.windows(4).position(|window| window == b"\r\n\r\n").ok_or("no HTTP answer")?;
    let status = String::from_utf8_lossy(&response[..at]).lines().next().unwrap_or_default().to_owned();
    if status.split_whitespace().nth(1) != Some("200") {
        return Err(format!("it answered {}", zydra_agent_ui::text::plain(&status)));
    }
    let body: Value = serde_json::from_slice(&response[at + 4..]).map_err(|_| "its model list isn't JSON".to_owned())?;
    body["data"]
        .as_array()
        .and_then(|models| models.iter().find_map(|model| model["id"].as_str()))
        .filter(|id| !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| "it lists no model".to_owned())
}

/// OpenCode's configuration (`OPENCODE_CONFIG_CONTENT`) for `model` at
/// `provider`: that API as an OpenAI-compatible provider and the only
/// model, asking before everything but reads in the folder, as every window
/// session does, no sharing, no self-update. The zydra tools are allowed
/// here, since the desktop asks for them with its own cards.
///
/// Sessions run as an agent of ours, `agent`: rules of OpenCode's own `build`
/// agent, or another default agent, in the folder's `opencode.json` come
/// after the rules for all agents and could allow everything. `agent` is new
/// at each start, so that file can't name it. Its subagents are ours too,
/// since the file can give OpenCode's own rules of their own, and they only
/// look things up: OpenCode 1 never passes a subagent's question on, and
/// the turn would hang on it. OpenCode 2 reads these version 1 names too
/// (all checked: 1.19.5 and 2.6.6).
pub fn opencode_config(provider: &Provider, model: &str, agent: &str) -> String {
    // The last rule that matches counts, and they come out sorted: "*" is
    // the first.
    let mut rules = json!({
        "*": "ask", "bash": "ask", "edit": "ask", "external_directory": "ask", "webfetch": "ask", "task": "deny",
        "glob": "allow", "grep": "allow", "list": "allow", "question": "allow", "skill": "allow", "todoread": "allow", "todowrite": "allow",
        "read": {"*": "allow", "*.env": "ask", "*.env.*": "ask", "*.env.example": "allow"},
    });
    for tool in super::mcp::tools().as_array().into_iter().flatten().filter_map(|tool| tool["name"].as_str()) {
        rules[format!("zydra_{tool}")] = "allow".into();
    }
    let mut main = rules.clone();
    main["task"] = json!({"*": "deny"});
    let mut agents = serde_json::Map::new();
    for (name, about) in [("general", "Researches a question over several steps and answers it. Reads files, changes nothing."), ("explore", "Finds files and code by name or content, fast. Changes nothing.")] {
        let name = format!("{agent}-{name}");
        main["task"][&name] = "allow".into();
        let reads = json!({"*": "deny", "glob": "allow", "grep": "allow", "list": "allow", "read": {"*": "allow", "*.env": "deny", "*.env.*": "deny", "*.env.example": "allow"}});
        agents.insert(name, json!({"mode": "subagent", "description": about, "permission": reads}));
    }
    agents.insert(agent.to_owned(), json!({"mode": "primary", "permission": main}));
    json!({
        "$schema": "https://opencode.ai/config.json",
        "provider": {"zydra": {"npm": "@ai-sdk/openai-compatible", "name": provider.name, "options": {"baseURL": provider.url}, "models": {model: {"name": model}}}},
        "model": format!("zydra/{model}"),
        "permission": rules,
        "default_agent": agent,
        "agent": agents,
        "share": "disabled",
        "autoupdate": false,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(recipe: &str, slot: &str, url: &str, protocol: &str) -> Provider {
        Provider { recipe: recipe.into(), name: recipe.into(), slot: slot.into(), url: url.into(), protocol: protocol.into() }
    }

    #[test]
    fn chosen_running_mcp_providers_become_session_servers_and_nothing_else() {
        let providers = [
            provider("hindsight", "memory", "http://127.0.0.1:8888/mcp", "mcp-http"),
            provider("notes", "knowledge", "http://127.0.0.1:7000/mcp", "mcp-http"),
            provider("ollama", "model", "http://127.0.0.1:11434/v1", "openai"),
            provider("github", "tools", "http://127.0.0.1:7100/mcp", "mcp-http"),
        ];
        let slots = Slots { model: Some("ollama".into()), memory: Some("hindsight".into()), knowledge: Some("stopped".into()), tools: vec!["github".into(), "github".into(), "ollama".into()], runner: None };
        let servers = servers(&slots, &providers, Path::new("/zydra"), Path::new("/home/u"));
        let names: Vec<&str> = servers.iter().map(|server| server["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["hindsight", "github"], "a stopped recipe, a twice-chosen one and one of another slot add nothing more");
        assert_eq!(servers[0], json!({"type": "http", "name": "hindsight", "url": "http://127.0.0.1:8888/mcp", "headers": []}));
        assert!(super::servers(&Slots::default(), &providers, Path::new("/zydra"), Path::new("/home/u")).is_empty());
    }

    #[test]
    fn choosing_the_built_in_notes_for_knowledge_starts_its_stdio_server() {
        let root = std::env::temp_dir().join(format!("zydra-slots-notes-{}", std::process::id()));
        let store = SlotStore::new(root.join("agentd").join("local"));
        let providers = store.providers();
        assert_eq!(providers, [Provider { recipe: "notes".into(), name: "Notes (~/notes)".into(), slot: "knowledge".into(), url: String::new(), protocol: "notes".into() }], "built in, with or without the runner's list");
        let slots = Slots { knowledge: Some("notes".into()), tools: vec!["notes".into()], ..Slots::default() };
        assert_eq!(
            servers(&slots, &providers, Path::new("/run/zydra"), Path::new("/home/u")),
            [json!({"name": "notes", "command": "/run/zydra", "args": ["agentd", "notes", "--dir", "/home/u/notes"], "env": []})],
            "once, for the Knowledge slot only"
        );
        // A running recipe can't take the built-in's name.
        std::fs::create_dir_all(root.join("agentd")).unwrap();
        let imposter = provider("notes", "knowledge", "http://127.0.0.1:7000/mcp", "mcp-http");
        let hindsight = provider("hindsight", "memory", "http://127.0.0.1:8888/mcp", "mcp-http");
        std::fs::write(root.join("agentd").join(PROVIDERS), serde_json::to_vec(&[imposter, hindsight]).unwrap()).unwrap();
        let providers = store.providers();
        assert_eq!(providers.iter().map(|provider| provider.recipe.as_str()).collect::<Vec<_>>(), ["hindsight", "notes"]);
        assert_eq!(servers(&slots, &providers, Path::new("/run/zydra"), Path::new("/home/u"))[0]["command"], "/run/zydra");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_model_slot_finds_its_running_server_and_asks_it_for_the_model() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap();
            let body = r#"{"object":"list","data":[{"id":"qwen3-1.7b","object":"model"},{"id":"other"}]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            String::from_utf8_lossy(&request[..read]).lines().next().unwrap().to_owned()
        });
        let providers = [provider("local-llm", "model", &format!("http://127.0.0.1:{port}/v1"), "openai"), provider("hindsight", "memory", "http://127.0.0.1:8888/mcp", "mcp-http")];
        let slots = Slots { model: Some("local-llm".into()), ..Slots::default() };
        let chosen = model_provider(&slots, &providers).expect("the running model recipe");
        assert_eq!(first_model(&chosen.url).unwrap(), "qwen3-1.7b");
        assert_eq!(server.join().unwrap(), "GET /v1/models HTTP/1.0");
        assert!(model_provider(&Slots { model: Some("hindsight".into()), ..Slots::default() }, &providers).is_none(), "a memory recipe is no model");
        assert!(model_provider(&Slots::default(), &providers).is_none());
        let config: Value = serde_json::from_str(&opencode_config(chosen, "qwen3-1.7b", "zydra-1f")).unwrap();
        assert_eq!(config["model"], "zydra/qwen3-1.7b");
        assert_eq!(config["provider"]["zydra"]["options"]["baseURL"], chosen.url.as_str());
        // Sessions run as our agent, which asks for all but reads in the
        // folder and the tools the desktop asks for itself.
        assert_eq!(config["default_agent"], "zydra-1f");
        for rules in [&config["permission"], &config["agent"]["zydra-1f"]["permission"]] {
            assert!(["*", "bash", "edit", "webfetch", "external_directory"].iter().all(|key| rules[*key] == "ask"), "{rules}");
            assert_eq!((&rules["read"]["*"], &rules["zydra_send_keys"]), (&json!("allow"), &json!("allow")));
            let allowed = rules.as_object().unwrap().iter().filter(|(key, rule)| *rule == "allow" && key.contains('*')).count();
            assert_eq!(allowed, 0, "tools are allowed by their whole name");
        }
        // Subagents of ours alone, which never ask and only read.
        assert_eq!(config["agent"]["zydra-1f"]["permission"]["task"], json!({"*": "deny", "zydra-1f-general": "allow", "zydra-1f-explore": "allow"}));
        assert_eq!(config["agent"].as_object().unwrap().len(), 3);
        for name in ["zydra-1f-general", "zydra-1f-explore"] {
            let agent = &config["agent"][name];
            assert_eq!((&agent["mode"], &agent["permission"]["*"], &agent["permission"]["read"]["*.env"]), (&json!("subagent"), &json!("deny"), &json!("deny")));
            assert!(!agent.to_string().contains("\"ask\""), "{agent}");
        }
        // Nothing listening: an error, not a hang.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(first_model(&format!("http://127.0.0.1:{closed}/v1")).is_err());
    }

    #[test]
    fn the_runners_list_is_read_strictly_and_the_choices_survive_a_restart() {
        let root = std::env::temp_dir().join(format!("zydra-slots-{}", std::process::id()));
        let store = SlotStore::new(root.join("agentd").join("local"));
        assert_eq!(store.providers().len(), 1, "no list, only the built-in notes");
        std::fs::create_dir_all(root.join("agentd")).unwrap();
        let listed = vec![
            provider("hindsight", "memory", "http://127.0.0.1:8888/mcp", "mcp-http"),
            provider("far", "tools", "https://example.com/mcp", "mcp-http"),
            provider("odd", "dreams", "http://127.0.0.1:1/mcp", "mcp-http"),
            provider("evil\u{1b}[2J", "tools", "http://127.0.0.1:2/mcp", "mcp-http"),
        ];
        std::fs::write(root.join("agentd").join(PROVIDERS), serde_json::to_vec(&listed).unwrap()).unwrap();
        assert_eq!(store.providers()[..1], listed[..1], "only this machine's, a known slot, plain names");
        assert_eq!(store.providers().len(), 2, "and the built-in notes");
        assert_eq!(store.load(), Slots::default());
        let slots = Slots { memory: Some("hindsight".into()), ..Slots::default() };
        store.save(&slots).unwrap();
        assert_eq!(SlotStore::new(root.join("agentd").join("local")).load(), slots);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A model server that answers after its first read and closes with
    /// anything later unread (both test servers did): a request sent in
    /// pieces had the connection reset under the answer.
    #[test]
    fn the_model_list_comes_from_a_server_that_answers_after_one_read() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request);
                let body = r#"{"data":[{"id":"qwen3:1.7b"}]}"#;
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        for _ in 0..100 {
            assert_eq!(first_model(&url).as_deref(), Ok("qwen3:1.7b"));
        }
    }
}

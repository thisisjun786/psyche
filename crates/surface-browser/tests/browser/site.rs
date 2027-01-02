// SPDX-License-Identifier: AGPL-3.0-only
//! A small local site.
use std::net::SocketAddr;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const ORDER: &str = r#"<!doctype html><title>Order</title><h1>Order</h1>
<input placeholder="City" value="Seoul"><button>Send</button><p id="said">Nothing yet</p>
<script>document.querySelector("button").onclick = () =>
  said.textContent = "Sent " + document.querySelector("input").value</script>"#;

const PARTS: &str = r#"<!doctype html><title>Parts</title><table><tr><td>Tea</td><td>4</td></tr></table>
<p hidden>Not shown</p><canvas width="50" height="50"></canvas>
<div id="open"></div><div id="closed"></div>
<iframe src="/inner"></iframe><iframe src="http://localhost:PORT/other"></iframe>
<div aria-hidden="true"><iframe src="http://localhost:PORT/other?overlay"></iframe></div>
<script>
  document.getElementById("open").attachShadow({mode: "open"}).innerHTML = "<style>b {color: red}</style><b>Open part</b>";
  document.getElementById("closed").attachShadow({mode: "closed"}).innerHTML = "<button>Closed part</button>";
</script>"#;

const FORM: &str = r#"<!doctype html><title>Form</title>
<select aria-label="Size"><option value="s">Small</option><option value="l">Large</option></select>
<input type="date" aria-label="Day"><input type="range" aria-label="Volume" min="0" max="10" value="4">
<input type="color" aria-label="Paint" value='#00ff00'><textarea aria-label="Note">first</textarea>
<input aria-label="Asks" onfocus="alert('Hold on')"><input aria-label="Locked" readonly value="fixed"><div contenteditable aria-label="Free" role="textbox">old</div>
<label><input type="checkbox">Agree</label>
<fieldset disabled><select aria-label="Later"><option>One</option><option>Two</option></select><input aria-label="Closed"></fieldset>
<div id="short"><select aria-label="Short"><option>One</option><option>Two</option></select></div>
<button id="far" style="position: absolute; top: 3000px">Far</button>
<div style="position: relative; width: 200px; height: 40px"><button id="under">Under</button>
<div class="veil" style="position: absolute; inset: 0"></div></div>
<button id="ask" onclick="said.textContent = confirm('Sure?') ? 'yes' : 'no'">Ask</button>
<a href="/order" target="_blank">New tab</a><a href="/order">Same tab</a>
<p id="said"></p><p id="keys"></p>
<script>far.onclick = () => said.textContent = "far";
  far.ondblclick = () => said.textContent = "far twice";
  document.querySelector("label input").onclick = () => short.remove();
  onkeydown = e => keys.textContent += e.key + " "</script>"#;

const LAYERS: &str = r#"<!doctype html><title>Layers</title>
<div style="position: relative"><iframe src="/inner"></iframe>
<div id="veil" style="position: absolute; inset: 0"></div></div>
<div style="position: relative"><button>Below</button>
<iframe class="ad" src="/who" style="position: absolute; left: 0; top: 0"></iframe></div>
<div class="box" style="margin-top: 200px"><button style="pointer-events: none">Inert</button></div>
<a href='#saved'><span role="img" aria-label="Disk" style="pointer-events: none">D</span></a>
<button onclick="veil.remove()">Lift</button>"#;

const HIDDEN: &str = r#"<!doctype html><title>Hidden</title><iframe id="menu" src="/inner"></iframe>
<div hidden><iframe src="/layers"></iframe><iframe src="http://localhost:PORT/other"></iframe></div>
<iframe src="/order" style="visibility: hidden"></iframe>
<iframe src="http://localhost:PORT/other" width="0" height="0"></iframe>
<button onclick="menu.style.display = 'none'">Hide</button>"#;

/// Glides to where it is scrolled, as a page can ask for. A box and a frame move alone.
const LONG: &str = r#"<!doctype html><title>Long</title><style>html { scroll-behavior: smooth }</style>
<body style="height: 6000px"><p id="boxed"></p><p id="framed"></p>
<div id="box" style="width: 200px; height: 100px; overflow: auto"><button>Box</button>
<div style="height: 2000px"></div></div><iframe id="frame" src="/tall" width="200" height="100"></iframe>
<script>box.onscroll = () => boxed.textContent = "Box at " + Math.round(box.scrollTop);
  frame.onload = () => frame.contentWindow.onscroll = () =>
    framed.textContent = "Frame at " + Math.round(frame.contentWindow.scrollY)</script>"#;

/// Every way a page opens another tab.
const OPENS: &str = r#"<!doctype html><title>Opens</title>
<a href="/order" target="_blank">Link</a>
<a href="/order" target="_blank" rel="opener">Kept</a>
<button onclick="window.open('/order')">Window</button>
<button onclick="window.open('/order', '', 'noopener')">Alone</button>"#;

pub async fn serve() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, address.port()));
        }
    });
    address
}

async fn answer(mut stream: TcpStream, port: u16) {
    let mut request = Vec::new();
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        let mut part = [0; 4096];
        match stream.read(&mut part).await {
            Ok(read @ 1..) => request.extend_from_slice(&part[..read]),
            _ => return,
        }
    }
    let request = String::from_utf8_lossy(&request).into_owned();
    let path = request.split(' ').nth(1).unwrap_or("/");
    let (more, body) = match path {
        "/order" => ("", ORDER.into()),
        "/parts" => ("", PARTS.replace("PORT", &port.to_string())),
        "/form" => ("", FORM.into()),
        "/layers" => ("", LAYERS.into()),
        "/hidden" => ("", HIDDEN.replace("PORT", &port.to_string())),
        "/opens" => ("", OPENS.into()),
        "/long" => ("", LONG.into()),
        "/tall" => (
            "",
            "<!doctype html><body style='height: 2000px'><button>Frame</button>".into(),
        ),
        "/inner" => (
            "",
            "<p>Inner words</p><button onclick='this.textContent=\"Pressed\"'>Inner</button><input aria-label=Inside value=old>"
                .into(),
        ),
        "/sign-in" => (
            "Set-Cookie: kept=for-a-year; Max-Age=31536000; HttpOnly\r\nSet-Cookie: brief=until-the-end; Path=/\r\n",
            "<p>Signed in</p>".into(),
        ),
        "/who" => {
            let cookie = request
                .lines()
                .find_map(|line| line.strip_prefix("Cookie: "));
            ("", format!("<p>Cookies: {};</p>", cookie.unwrap_or("none")))
        }
        _ => ("", "<p>Nothing here</p>".into()),
    };
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{more}Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(reply.as_bytes()).await.ok();
}

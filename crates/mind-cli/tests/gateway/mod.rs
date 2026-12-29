// SPDX-License-Identifier: AGPL-3.0-only
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    time::Duration,
};

pub fn receive(listener: &TcpListener) -> TcpStream {
    receive_body(listener).0
}

pub fn receive_body(listener: &TcpListener) -> (TcpStream, Vec<u8>) {
    let listener = listener.try_clone().unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _result = send.send(listener.accept());
    });
    let (mut socket, _) = recv
        .recv_timeout(Duration::from_secs(10))
        .expect("model call")
        .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut len = None;
    for header in Read::by_ref(&mut reader).lines() {
        let header = header.unwrap();
        if header.is_empty() {
            break;
        }
        if let Some(n) = header.to_lowercase().strip_prefix("content-length: ") {
            len = Some(n.parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; len.unwrap()];
    reader.read_exact(&mut body).unwrap();
    (socket, body)
}

pub fn reply(mut socket: TcpStream, text: &str) {
    let events = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":10}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ];
    let body = events
        .iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>();
    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
}

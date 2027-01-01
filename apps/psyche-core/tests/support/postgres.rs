// SPDX-License-Identifier: AGPL-3.0-only
//! A private route to the test server. Switch off all connections together
//! when the test reaches the point where storage should become unavailable.
pub fn route() -> (String, impl Fn(bool)) {
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    let var = |name| std::env::var(name).expect(name);
    let upstream: u16 = var("PGPORT").parse().unwrap();
    let route = TcpListener::bind("127.0.0.1:0").unwrap();
    let setting = format!(
        "host=127.0.0.1 port={} user={} dbname={}",
        route.local_addr().unwrap().port(),
        var("PGUSER"),
        var("PGDATABASE"),
    );
    let up = Arc::new(Mutex::new((true, Vec::<TcpStream>::new())));
    let state = up.clone();
    std::thread::spawn(move || {
        for client in route.incoming().map_while(Result::ok) {
            let mut state = state.lock().unwrap();
            if !state.0 {
                continue;
            }
            let server = TcpStream::connect(("127.0.0.1", upstream)).unwrap();
            for (from, to) in [(&client, &server), (&server, &client)] {
                let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut from, &mut to);
                    let _ = to.shutdown(Shutdown::Both);
                });
            }
            state.1.push(client);
        }
    });
    let switch = move |on: bool| {
        let mut state = up.lock().unwrap();
        state.0 = on;
        if on {
            return;
        }
        for stream in state.1.drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    };
    (setting, switch)
}

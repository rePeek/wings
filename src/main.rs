mod host;

fn main() {
    let (host, endpoint) = host::Host::start();
    wings_gui::run(endpoint);
    drop(host);
}

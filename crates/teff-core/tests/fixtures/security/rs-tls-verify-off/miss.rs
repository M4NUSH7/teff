fn client() {
    let _c = reqwest::Client::builder().danger_accept_invalid_certs(false).build();
}

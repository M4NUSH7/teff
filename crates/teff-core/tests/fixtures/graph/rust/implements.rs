// implements: Config -> Load
pub trait Load {
    fn load(&self);
}

pub struct Config;

impl Load for Config {
    fn load(&self) {}
}

use anyhow::Result;

pub async fn run_exec(_twin_addr: &str, _hosts: &[String], _cmd: &[String]) -> Result<i32> {
    anyhow::bail!("twingym exec proxy not yet implemented")
}

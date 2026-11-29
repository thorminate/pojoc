use std::{env, error::Error};

use pojoc_rpc_example::{
    call_list_tenant_users, call_list_users, router, tenant_user_query::TenantUserQuery,
    user_query::UserQuery,
};

mod ws;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [command, port] if command == "serve-ws" => {
            let listener =
                tokio::net::TcpListener::bind(("127.0.0.1", port.parse::<u16>()?)).await?;
            let server = std::sync::Arc::new(ws::server()?);
            println!("ws://{}/rpc/v1/echo", listener.local_addr()?);
            loop {
                let (stream, _) = listener.accept().await?;
                stream.set_nodelay(true)?;
                let server = server.clone();
                tokio::spawn(async move {
                    if let Err(error) = server.serve_buffered(stream, ws::echo).await {
                        eprintln!("{error}");
                    }
                });
            }
        }
        [command, url] if command == "call-ws" => {
            println!("{}", ws::call(url).await?);
        }
        [command, port] if command == "serve" => {
            let listener =
                tokio::net::TcpListener::bind(("127.0.0.1", port.parse::<u16>()?)).await?;
            println!("http://{}", listener.local_addr()?);
            axum::serve(listener, router()).await?;
        }
        [command, url, request_version, response_versions, rest @ ..]
            if command == "call" && rest.len() <= 1 =>
        {
            let query = UserQuery {
                region: rest.first().map(String::as_str),
                ..UserQuery::default()
            };
            let response_versions = response_versions
                .split(',')
                .map(str::parse)
                .collect::<Result<Vec<u64>, _>>()?;
            let response =
                call_list_users(url, &query, request_version.parse()?, &response_versions).await?;
            println!("{}", serde_json::to_string(&response.decode()?)?);
        }
        [command, url, tenant_id] if command == "call-tenant" => {
            let query = TenantUserQuery {
                tenant_id,
                ..TenantUserQuery::default()
            };
            let response = call_list_tenant_users(url, &query, &[1, 2, 3]).await?;
            println!("{}", serde_json::to_string(&response.decode()?)?);
        }
        _ => {
            return Err(
                "usage: serve PORT | serve-ws PORT | call-ws URL | call URL REQUEST_VERSION RESPONSE_VERSIONS [REGION] | call-tenant URL TENANT_ID".into(),
            );
        }
    }
    Ok(())
}

use super::*;

fn api_err(code: u16) -> kube::Error {
    kube::Error::Api(
        kube::core::Status::failure("denied", "Forbidden")
            .with_code(code)
            .boxed(),
    )
}

mod browse;
mod kind;
mod kube_api;
mod operations;
mod policy_invalid;

//! Servidor de webhooks do Bitbucket e do GitHub (o `serve` no terminal e o receptor dentro do app).

/// Conta do keyring com o segredo compartilhado do webhook.
pub const SECRET_ACCOUNT: &str = "webhook-secret";

pub mod control;

pub mod receiver;

pub mod signature;

pub mod event;

pub mod server;

pub mod sweep;

pub mod scheduler;

pub mod review_job;

pub mod comment_job;

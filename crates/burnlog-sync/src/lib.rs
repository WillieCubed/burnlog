//! Zero-prompt `burnlog-bundle-v1` archive and SSH, shared-folder, and S3/R2 sync transports.

mod bundle;
mod legacy;
mod transport_folder;
mod transport_s3;
mod transport_ssh;

pub use bundle::{
    BUNDLE_FORMAT, BUNDLE_SCHEMA_VERSION, BundleLine, ImportSummary, export_bundle_zstd,
    import_bundle_zstd,
};
pub use legacy::import_legacy_v03;
pub use transport_folder::{pull_folder, push_folder};
pub use transport_s3::{S3Config, pull_s3_peer, push_s3, sigv4_auth_header};
pub use transport_ssh::pull_ssh;

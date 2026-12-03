# Values for the GitHub repository variables and Cloudflare's rules. Not secrets, but they identify the private
# infrastructure: keep them out of this public repository (set them in GitHub / Cloudflare, not in files).

output "workload_identity_provider" {
  description = "Repository variable GCP_DOWNLOADS_WIF_PROVIDER (google-github-actions/auth's workload_identity_provider)."
  value       = google_iam_workload_identity_pool_provider.bitx.name
}

output "bucket" {
  description = "Repository variable GCP_DOWNLOADS_BUCKET."
  value       = google_storage_bucket.downloads.name
}

output "origin_path_prefix" {
  description = "Cloudflare's URL rewrite for get.bit.dev: /<bucket> prepended to the path (path-style GCS origin)."
  value       = "/${google_storage_bucket.downloads.name}"
}

output "publisher_principal" {
  value = google_storage_bucket_iam_member.publisher.member
}

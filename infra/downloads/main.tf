# bitx's download infrastructure: a write-once GCS bucket served by https://get.bit.dev (Cloudflare in front), and
# keyless publishing from GitHub Actions through direct Workload Identity Federation.

# the project is created by hand, isolated from production; this only reads it
data "google_project" "downloads" {
  project_id = var.project_id
}

locals {
  project = data.google_project.downloads.project_id
  services = [
    "storage.googleapis.com",
    "iam.googleapis.com",                  # workload identity pools
    "sts.googleapis.com",                  # GitHub OIDC token -> federated access token
    "cloudresourcemanager.googleapis.com", # project IAM, audit config
    "orgpolicy.googleapis.com",            # the project's key policies
    "billingbudgets.googleapis.com",
    "logging.googleapis.com",
  ]
}

resource "google_project_service" "apis" {
  for_each           = toset(local.services)
  project            = local.project
  service            = each.value
  disable_on_destroy = false
}

# --- guardrails -----------------------------------------------------------------------------------------------------
# no service account keys in this project, ever: publishing is keyless and nothing else needs one
resource "google_org_policy_policy" "no_sa_key_creation" {
  name   = "projects/${local.project}/policies/iam.disableServiceAccountKeyCreation"
  parent = "projects/${local.project}"
  spec {
    rules {
      enforce = "TRUE"
    }
  }
  depends_on = [google_project_service.apis]
}

resource "google_org_policy_policy" "no_sa_key_upload" {
  name   = "projects/${local.project}/policies/iam.disableServiceAccountKeyUpload"
  parent = "projects/${local.project}"
  spec {
    rules {
      enforce = "TRUE"
    }
  }
  depends_on = [google_project_service.apis]
}

# object writes (who published what, as the federated principal) in Cloud Audit Logs; admin activity (IAM, bucket
# settings) is always logged. Reads aren't: they're public and anonymous.
resource "google_project_iam_audit_config" "storage_writes" {
  project = local.project
  service = "storage.googleapis.com"
  audit_log_config {
    log_type = "DATA_WRITE"
  }
  audit_log_config {
    log_type = "ADMIN_READ"
  }
}

# --- the bucket -----------------------------------------------------------------------------------------------------
resource "google_storage_bucket" "downloads" {
  name                        = var.bucket_name
  project                     = local.project
  location                    = var.bucket_location
  storage_class               = "STANDARD"
  uniform_bucket_level_access = true
  # public read is granted below (get only, no listing); "enforced" would block it
  public_access_prevention = "inherited"
  force_destroy            = false

  # artifacts are write-once (the publisher can't replace or delete); soft delete keeps anything an admin deletes
  # recoverable. No object versioning: nothing is ever overwritten.
  soft_delete_policy {
    retention_duration_seconds = var.soft_delete_days * 86400
  }

  labels = {
    purpose = "downloads"
  }

  lifecycle {
    prevent_destroy = true
  }

  depends_on = [google_project_service.apis]
}

# public read: storage.objects.get only. roles/storage.objectViewer would add storage.objects.list - anyone could
# enumerate the bucket. With get only, objects are read by exact name and a missing one answers 403.
resource "google_project_iam_custom_role" "public_object_reader" {
  project     = local.project
  role_id     = "publicObjectReader"
  title       = "Public object reader (get only, no list)"
  description = "Read objects by exact name, no listing. Granted to allUsers on the download bucket."
  permissions = ["storage.objects.get"]
}

resource "google_storage_bucket_iam_member" "public_read" {
  bucket = google_storage_bucket.downloads.name
  role   = google_project_iam_custom_role.public_object_reader.name
  member = "allUsers"
}

# --- keyless publishing: GitHub Actions OIDC -> direct Workload Identity Federation ---------------------------------
resource "google_iam_workload_identity_pool" "github" {
  project                   = local.project
  workload_identity_pool_id = "github-releases"
  display_name              = "GitHub release workflows"
  description               = "GitHub Actions OIDC identities allowed to publish bitx release artifacts"
  depends_on                = [google_project_service.apis]
}

resource "google_iam_workload_identity_pool_provider" "bitx" {
  project                            = local.project
  workload_identity_pool_id          = google_iam_workload_identity_pool.github.workload_identity_pool_id
  workload_identity_pool_provider_id = "bitx-release"
  display_name                       = "Cocycles/bitx release-npm.yml"
  description                        = "Only Cocycles/bitx's release-npm.yml, dispatched on main"

  oidc {
    issuer_uri = "https://token.actions.githubusercontent.com"
  }

  attribute_mapping = {
    "google.subject"                = "assertion.sub"
    "attribute.repository_id"       = "assertion.repository_id"
    "attribute.repository_owner_id" = "assertion.repository_owner_id"
    "attribute.ref"                 = "assertion.ref"
    "attribute.workflow_ref"        = "assertion.workflow_ref"
    "attribute.event_name"          = "assertion.event_name"
  }

  # any other token is refused at the exchange, before IAM is consulted. Numeric ids first: a renamed or re-created
  # organization or repository can't satisfy them.
  attribute_condition = join(" && ", [
    "assertion.repository_owner_id == '${var.github_owner_id}'",
    "assertion.repository_id == '${var.github_repository_id}'",
    "assertion.ref == '${var.release_ref}'",
    "assertion.ref_type == 'branch'",
    "assertion.event_name == 'workflow_dispatch'",
    "assertion.workflow_ref == '${var.github_repository}/${var.workflow_path}@${var.release_ref}'",
  ])
}

# the publisher: create objects in this bucket and nothing else - no read, no delete (so no overwrite), no bucket or
# IAM changes, no other resource. Direct federation: the federated principal itself, no service account.
resource "google_storage_bucket_iam_member" "publisher" {
  bucket = google_storage_bucket.downloads.name
  role   = "roles/storage.objectCreator"
  member = local.publisher
}

# the one exception to write-once: the publisher may replace (delete, then create) the three pointers at the
# bucket's root - latest, install.sh, install.ps1 - and no other object. Versioned files stay create-only.
locals {
  publisher = "principalSet://iam.googleapis.com/${google_iam_workload_identity_pool.github.name}/attribute.repository_id/${var.github_repository_id}"
  pointers  = ["latest", "install.sh", "install.ps1"]
}

resource "google_project_iam_custom_role" "pointer_replacer" {
  project     = local.project
  role_id     = "downloadPointerReplacer"
  title       = "Download pointer replacer"
  description = "Delete, so the release workflow can replace latest, install.sh and install.ps1 (scoped by an IAM condition)."
  permissions = ["storage.objects.delete"]
}

resource "google_storage_bucket_iam_member" "publisher_pointers" {
  bucket = google_storage_bucket.downloads.name
  role   = google_project_iam_custom_role.pointer_replacer.name
  member = local.publisher
  condition {
    title       = "pointers-only"
    description = "Only the root pointers: latest, install.sh, install.ps1"
    expression = join(" || ", [
      for p in local.pointers : "resource.name == \"projects/_/buckets/${google_storage_bucket.downloads.name}/objects/${p}\""
    ])
  }
}

# --- cost -----------------------------------------------------------------------------------------------------------
# alerts to the billing account's admins at 50%, 90% and 100% of actual spend, and on forecasting 100%
resource "google_billing_budget" "downloads" {
  billing_account = var.billing_account
  display_name    = "${local.project} downloads"

  budget_filter {
    projects = ["projects/${data.google_project.downloads.number}"]
  }

  amount {
    specified_amount {
      units = tostring(var.monthly_budget)
    }
  }

  threshold_rules {
    threshold_percent = 0.5
  }
  threshold_rules {
    threshold_percent = 0.9
  }
  threshold_rules {
    threshold_percent = 1.0
  }
  threshold_rules {
    threshold_percent = 1.0
    spend_basis       = "FORECASTED_SPEND"
  }

  depends_on = [google_project_service.apis]
}

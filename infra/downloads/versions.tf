terraform {
  required_version = ">= 1.5"

  required_providers {
    google = {
      source  = "hashicorp/google"
      version = ">= 6.0, < 8.0"
    }
  }

  # State holds every identifier of the infrastructure - it's never committed (see .gitignore). Keep it in a private
  # GCS bucket: `terraform init -backend-config=backend.hcl`, with backend.hcl (git-ignored) holding
  #   bucket = "<state bucket>"
  #   prefix = "downloads"
  backend "gcs" {}
}

provider "google" {
  project = var.project_id
  # bill API quota (budgets, org policy) to this project, not to the caller's default one
  billing_project       = var.project_id
  user_project_override = true
}

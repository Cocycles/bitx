# This repository is public: the infrastructure's identifiers (project, billing account, bucket) have no defaults
# here - they're set in terraform.tfvars, which is git-ignored (terraform.tfvars.example lists them).
# GitHub's numeric ids are public (api.github.com), so they have defaults.

variable "project_id" {
  description = "The download infrastructure's own project, isolated from production (created by hand)."
  type        = string
}

variable "billing_account" {
  description = "Billing account the project is linked to - for the budget alert."
  type        = string
}

variable "bucket_name" {
  description = "The download bucket (globally unique). Users never see it: get.bit.dev rewrites to it."
  type        = string
}

variable "bucket_location" {
  description = "US multi-region: Cloudflare fronts it worldwide; storage is a few GB, so location barely matters for cost."
  type        = string
  default     = "US"
}

variable "soft_delete_days" {
  description = "Deleted objects stay recoverable this long (7-90)."
  type        = number
  default     = 30
}

variable "monthly_budget" {
  description = "Budget alert amount, in the billing account's currency (expected spend: a few dollars a month)."
  type        = number
  default     = 25
}

# GitHub - numeric ids are immutable: a renamed or re-created org or repository can't take over the trust
variable "github_owner_id" {
  description = "Numeric id of the Cocycles GitHub organization."
  type        = string
  default     = "6418174"
}

variable "github_repository_id" {
  description = "Numeric id of the Cocycles/bitx repository."
  type        = string
  default     = "1476683014"
}

variable "github_repository" {
  description = "owner/name, for the workflow_ref check (the numeric ids are checked too)."
  type        = string
  default     = "Cocycles/bitx"
}

variable "workflow_path" {
  description = "The only workflow that may publish."
  type        = string
  default     = ".github/workflows/release-npm.yml"
}

variable "release_ref" {
  description = "The only ref a publishing run may come from (releases are dispatched by hand from main)."
  type        = string
  default     = "refs/heads/main"
}

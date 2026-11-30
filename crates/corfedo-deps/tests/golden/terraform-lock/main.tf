module "network" {
  source = "git::https://user:token@example.com/org/network.git?ref=v1.2.0"
}

module "pinned" {
  source = "github.com/org/pinned?ref=4c129667b24f3d6a0e9e2d1c8a8b4b3e7f6a1e88"
}

module "archive" {
  source = "https://example.com/modules/vpc.zip?archive=zip&token=secret"
}

module "ssh" {
  source = "git@github.com:org/ssh-module.git"
}

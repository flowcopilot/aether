defmodule AetherHub.MixProject do
  use Mix.Project

  def project do
    [
      app: :aether_hub,
      version: "0.1.1",
      elixir: "~> 1.20",
      elixirc_paths: elixirc_paths(Mix.env()),
      start_permanent: Mix.env() == :prod,
      deps: deps(),
      aliases: aliases(),
      # New releases wait a week before Hex resolves them. A locked release
      # with a security advisory lifts the wait for its package.
      hex: [cooldown: "7d"],
      releases: [aether_hub: [include_executables_for: [:unix]]]
    ]
  end

  def application do
    [
      extra_applications: [:logger, :crypto],
      mod: {AetherHub.Application, []}
    ]
  end

  def cli do
    [preferred_envs: [precommit: :test]]
  end

  # Checks only: no step changes a tracked file.
  defp aliases do
    [
      precommit: [
        "deps.get --check-locked",
        "deps.unlock --check-unused",
        "hex.audit",
        "format --check-formatted",
        "compile --warnings-as-errors",
        "test"
      ]
    ]
  end

  defp elixirc_paths(:test), do: ["lib", "test/support"]
  defp elixirc_paths(_), do: ["lib"]

  defp deps do
    [
      {:bandit, "~> 1.15"},
      {:plug, "~> 1.21"},
      {:ecto_sqlite3, "~> 0.27.0"},
      {:stream_data, "~> 1.4", only: [:dev, :test]}
    ]
  end
end

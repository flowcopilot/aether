defmodule AetherHub.Repo.Migrations.BoundHubWrites do
  use Ecto.Migration

  def change do
    create table(:write_rate_limits, primary_key: false) do
      add :bucket, :string, primary_key: true
      add :key, :string, primary_key: true
      add :window_start, :integer, primary_key: true
      add :expires_at, :integer, null: false
      add :hits, :integer, null: false
    end

    create index(:write_rate_limits, [:expires_at])

    alter table(:released_names) do
      add :latest, :boolean, null: false, default: false
    end

    # listings.expires_at already has an index.
    create index(:owner_links, [:expires_at])
    create index(:owner_links, [:created_at], where: "confirm_signature IS NULL")
  end
end

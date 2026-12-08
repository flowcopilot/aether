defmodule AetherHub.RateLimit do
  @moduledoc """
  Fixed windows per bucket and key. Each bucket has a limit and a window
  length in seconds; a limit of 0 turns the bucket off. The `:rate_limits`
  setting overrides the defaults. Request counts stay in ETS. Counts for
  successful writes commit in the same SQLite transaction as the write.
  """
  use GenServer

  alias AetherHub.{Clock, Repo}

  @table :aether_hub_rate_limit
  @source_slots 65_536
  @defaults %{
    admission_ip: {600, 60},
    admission_total: {60_000, 60},
    request: {120, 60},
    search: {30, 60},
    search_ip: {120, 60},
    rename: {5, 86_400},
    new_account_ip: {20, 3_600},
    access_request: {10, 86_400},
    owner_claim: {30, 60},
    directory_ip: {60, 60}
  }

  def start_link(_opts), do: GenServer.start_link(__MODULE__, nil, name: __MODULE__)

  @doc "Limits the work that requests can start before signature verification."
  def admit(ip) do
    # Source slots bound the number of entries, even if a client can change
    # its address. IPv6 privacy addresses in one /64 share a source limit.
    source = :erlang.phash2(network(ip), @source_slots)

    with :ok <- hit(:admission_ip, source), do: hit(:admission_total, :all)
  end

  defp network({a, b, c, d, _, _, _, _}), do: {a, b, c, d, 0, 0, 0, 0}
  defp network(ip), do: ip

  @doc "Counts one hit of `key` in `bucket`. `:rate_limited` when it is over the limit."
  def hit(bucket, key) do
    case limit(bucket) do
      {0, _seconds} ->
        :ok

      {limit, seconds} ->
        if increment(bucket, key, seconds) > limit, do: :rate_limited, else: :ok
    end
  end

  @doc """
  Counts a write within its transaction. Rolls back with `:rate_limited`
  when it is over the limit. A failed write does not use a hit.
  """
  def count_write!(bucket, key) do
    case limit(bucket) do
      {0, _seconds} ->
        :ok

      {limit, seconds} ->
        start = div(Clock.now(), seconds) * seconds
        scope = if is_tuple(key), do: key |> :inet.ntoa() |> List.to_string(), else: key

        %{num_rows: count} =
          Repo.query!(
            """
            INSERT INTO write_rate_limits (bucket, key, window_start, expires_at, hits)
            VALUES (?1, ?2, ?3, ?4, 1)
            ON CONFLICT (bucket, key, window_start) DO UPDATE SET hits = hits + 1
            WHERE hits < ?5
            """,
            [Atom.to_string(bucket), scope, start, start + seconds, limit]
          )

        if count == 0, do: Repo.rollback(:rate_limited), else: :ok
    end
  end

  @doc "The `{limit, seconds}` of `bucket`."
  def limit(bucket) do
    overrides = Application.get_env(:aether_hub, :rate_limits, %{})
    Map.get(overrides, bucket) || Map.fetch!(@defaults, bucket)
  end

  defp increment(bucket, key, seconds) do
    window = div(Clock.now(), seconds)
    row = {bucket, key, window}
    :ets.update_counter(@table, row, {2, 1}, {row, 0, (window + 1) * seconds})
  end

  def sweep do
    :ets.select_delete(@table, [{{:_, :_, :"$1"}, [{:"=<", :"$1", Clock.now()}], [true]}])
    :ok
  end

  def sweep_writes do
    Repo.query!("DELETE FROM write_rate_limits WHERE expires_at <= ?1", [Clock.now()])
    :ok
  end

  @impl true
  def init(nil) do
    :ets.new(@table, [:named_table, :public, :set, write_concurrency: true])
    {:ok, nil}
  end
end

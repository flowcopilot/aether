defmodule AetherHub.Accounts do
  @moduledoc """
  Accounts and what goes with them. A rename and a deletion end the rows
  that name the agent; a block ends what two nodes shared. Each cascade is
  listed here, in one place.
  """

  alias AetherHub.{Account, AccountCache, Blocks, Clock, Contacts, Invites, Listings, Names}
  alias AetherHub.{OwnerLinks, Protocol, RateLimit, Repo, Versions}

  @kinds Protocol.kinds()
  @service Protocol.kind(:service)
  @account_keys ["name", "kind", "searchable"]

  @doc "Reads the current account inside a writer transaction, or rolls it back."
  def in_write!(endpoint), do: Repo.get(Account, endpoint) || Repo.rollback(:no_account)

  @doc """
  The account that a signed request acts as, from `AetherHub.AccountCache`.
  Every write to the `accounts` table in this module invalidates the cache.
  """
  def fetch(endpoint), do: AccountCache.fetch(endpoint)

  def json(%Account{} = account) do
    %{
      "handle" => Account.full_name(account),
      "name" => account.name,
      "number" => account.number,
      "endpoint" => account.endpoint,
      "kind" => account.kind,
      "searchable" => account.searchable
    }
  end

  @doc """
  Claims an account for `endpoint`, or changes its name or search setting.
  The current name and its write quota are checked in the same transaction
  as the change.
  """
  def put(endpoint, %{} = body, client_ip) do
    with :ok <- valid_body(body) do
      result =
        Versions.commit(fn ->
          account = Repo.get(Account, endpoint)
          wanted = Map.merge(current(account), body)

          if wanted["kind"] == @service and wanted["searchable"], do: Repo.rollback(:invalid)

          result =
            if account == nil,
              do: claim(endpoint, wanted, client_ip),
              else: change(account, wanted)

          AccountCache.invalidate(endpoint)
          result
        end)

      AccountCache.invalidate(endpoint)
      result
    end
  end

  def put(_endpoint, _body, _client_ip), do: {:error, :invalid}

  defp valid_body(body) do
    valid =
      Enum.all?(Map.keys(body), &(&1 in @account_keys)) and
        (not Map.has_key?(body, "name") or Names.valid_name?(body["name"])) and
        (not Map.has_key?(body, "kind") or body["kind"] in @kinds) and
        (not Map.has_key?(body, "searchable") or is_boolean(body["searchable"]))

    if valid, do: :ok, else: {:error, :invalid}
  end

  defp current(nil), do: %{"kind" => Protocol.default_kind(), "searchable" => false}

  defp current(%Account{} = account),
    do: %{"name" => account.name, "kind" => account.kind, "searchable" => account.searchable}

  defp claim(endpoint, %{"name" => name, "kind" => kind, "searchable" => searchable}, client_ip) do
    case Names.last_released(endpoint) do
      %{kind: previous} when kind != previous -> Repo.rollback(:invalid)
      %{name: previous} when name != previous -> RateLimit.count_write!(:rename, endpoint)
      _ -> :ok
    end

    RateLimit.count_write!(:new_account_ip, client_ip)

    account =
      Repo.insert!(%Account{
        endpoint: endpoint,
        name: name,
        number: number!(name, endpoint, Names.released_numbers(name, endpoint)),
        kind: kind,
        searchable: searchable,
        created_at: Clock.now(),
        version: 1
      })

    {json(account), []}
  end

  defp claim(_endpoint, _wanted, _client_ip), do: Repo.rollback(:invalid)

  defp change(%Account{} = account, %{"name" => name, "kind" => kind, "searchable" => searchable}) do
    cond do
      kind != account.kind ->
        Repo.rollback(:invalid)

      name != account.name ->
        rename(account, name, searchable)

      true ->
        changed = account |> Ecto.Changeset.change(searchable: searchable) |> Repo.update!()
        {json(changed), []}
    end
  end

  defp rename(%Account{endpoint: endpoint} = account, name, searchable) do
    RateLimit.count_write!(:rename, endpoint)
    number = number!(name, endpoint, [account.number | Names.released_numbers(name, endpoint)])
    Names.release(account.name, account.number, endpoint, account.kind)
    end_named_rows(endpoint)

    renamed =
      account
      |> Ecto.Changeset.change(name: name, number: number, searchable: searchable)
      |> Repo.update!()

    {json(renamed), [endpoint | Invites.counterparts(endpoint)]}
  end

  defp number!(name, endpoint, preferred) do
    case Names.pick_number(name, endpoint, preferred) do
      {:ok, number} -> number
      {:error, :taken} -> Repo.rollback(:taken)
    end
  end

  # A listing and an owner link name the agent, so they end with the name.
  defp end_named_rows(endpoint) do
    with {:error, reason} <- Listings.delete(endpoint), do: Repo.rollback(reason)
    OwnerLinks.delete_for(endpoint)
  end

  @doc """
  Deletes `account`, its invites, its contacts and the rows that name it.
  Its tag stays with the key, with its type; blocks stay too.
  """
  def delete(%Account{endpoint: endpoint}) do
    result =
      Versions.commit(fn ->
        account = in_write!(endpoint)
        touched = [endpoint | Invites.counterparts(endpoint) ++ Contacts.dependents(endpoint)]
        Names.release(account.name, account.number, endpoint, account.kind)
        Invites.delete_for(endpoint)
        Contacts.delete_for(endpoint)
        end_named_rows(endpoint)
        Repo.delete!(account)
        AccountCache.invalidate(endpoint)
        {:ok, touched}
      end)

    AccountCache.invalidate(endpoint)
    result
  end

  ## Blocks

  @doc """
  `account` blocks `blocked`: the open invites between the two, their
  contact pair and their owner links go, and later rows from `blocked`
  exist for it alone.
  """
  def block(%Account{endpoint: endpoint}, blocked) do
    with :ok <- Protocol.validate_endpoint(blocked),
         false <- blocked == endpoint do
      Versions.commit(fn -> block_in_write(endpoint, blocked) end)
    else
      # A bad endpoint, or the node itself.
      _ -> {:error, :invalid}
    end
  end

  @doc "Blocks the other side of the open row `id`."
  def block_through(%Account{endpoint: endpoint}, id) do
    Versions.commit(fn ->
      other = Repo.ok!(Invites.block_target(endpoint, id))
      block_in_write(endpoint, other)
    end)
  end

  defp block_in_write(endpoint, blocked) do
    in_write!(endpoint)

    case Repo.ok!(Blocks.put(endpoint, blocked)) do
      :existing ->
        {:ok, []}

      :added ->
        touched = Invites.delete_between(endpoint, blocked)
        contacts = Contacts.delete_between(endpoint, blocked)
        OwnerLinks.delete_between(endpoint, blocked)
        {:ok, if(contacts == 0, do: [endpoint | touched], else: [endpoint, blocked | touched])}
    end
  end

  def unblock(%Account{endpoint: endpoint}, blocked) do
    with :ok <- Protocol.validate_endpoint(blocked) do
      case Repo.atomic(fn ->
             in_write!(endpoint)

             case Blocks.delete(endpoint, blocked) do
               :ok -> :ok
               {:error, reason} -> Repo.rollback(reason)
             end
           end) do
        {:ok, :ok} -> :ok
        error -> error
      end
    end
  end

  def blocks(%Account{endpoint: endpoint}), do: {:ok, %{"blocks" => Blocks.list(endpoint)}}
end

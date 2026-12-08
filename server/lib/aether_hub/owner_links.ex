defmodule AetherHub.OwnerLinks do
  @moduledoc """
  Owner links: a service agent linked to the personal agent of its owner.
  The personal node signs a claim for the full name of the service, and the
  service node signs a confirm for the personal endpoint. Then the listing
  of the service shows the full name of the owner. A service has at most one
  owner.

  Both signatures are kept, so a node can check the link again.
  """

  import Ecto.Query

  alias AetherHub.{Account, Accounts, Blocks, Clock, Names, OwnerLink, Protocol}
  alias AetherHub.{RateLimit, ReadRepo, Repo, Signed}

  @max_seconds Protocol.limit(:owner_link_max_days) * 86_400
  @claim_seconds Protocol.limit(:owner_claim_seconds)
  @max_open_claims Protocol.limit(:max_open_claims)
  @max_links Protocol.limit(:max_owner_links)
  @personal Protocol.kind(:personal)
  @service Protocol.kind(:service)

  @doc """
  The personal agent `account` claims the service agent in `body`. A new
  claim for the same service replaces the old link, which the service must
  confirm again.
  """
  def claim(
        %Account{kind: @personal, endpoint: endpoint},
        %{"service" => service, "expiresAt" => expires_at, "signature" => signature} = body
      )
      when map_size(body) == 3 and is_binary(service) and is_integer(expires_at) and
             is_binary(signature) do
    now = Clock.now()
    message = Signed.owner_claim_message(endpoint, service, expires_at)

    if expires_at > now and expires_at <= now + @max_seconds and
         Signed.valid?(endpoint, message, signature) do
      case RateLimit.hit(:owner_claim, endpoint) do
        :ok -> claim_in_write(endpoint, service, expires_at, signature, now)
        :rate_limited -> {:error, :rate_limited}
      end
    else
      {:error, :invalid}
    end
  end

  def claim(
        %Account{kind: @service},
        %{"service" => service, "expiresAt" => expires_at, "signature" => signature} = body
      )
      when map_size(body) == 3 and is_binary(service) and is_integer(expires_at) and
             is_binary(signature),
      do: {:error, :forbidden}

  def claim(%Account{}, _body), do: {:error, :invalid}

  defp claim_in_write(endpoint, service, expires_at, signature, now) do
    Repo.atomic(fn ->
      me = Accounts.in_write!(endpoint)
      target = Repo.ok!(Names.find(service, @service))
      within_limits!(me.endpoint, target.endpoint)

      Repo.delete_all(
        from l in OwnerLink,
          where: l.service_endpoint == ^target.endpoint and l.personal_endpoint == ^me.endpoint
      )

      Repo.insert!(%OwnerLink{
        id: Repo.new_id(),
        service_endpoint: target.endpoint,
        personal_endpoint: me.endpoint,
        service_handle: service,
        expires_at: expires_at,
        claim_signature: signature,
        hidden_from: Blocks.hidden_from(target.endpoint, me.endpoint),
        created_at: now
      })
      |> json(Account.full_name(target), Account.full_name(me), me.endpoint)
    end)
  end

  # Counts the live rows only, as the reads do: an expired row that the
  # sweeper has not removed yet counts for nothing.
  defp within_limits!(personal, service) do
    others =
      from(l in live(),
        where: l.personal_endpoint == ^personal and l.service_endpoint != ^service
      )

    open = Repo.aggregate(from(l in others, where: is_nil(l.confirm_signature)), :count)

    if open >= @max_open_claims or Repo.aggregate(others, :count) >= @max_links,
      do: Repo.rollback(:limit)
  end

  @doc "The service agent `account` confirms the claim `id` with the signature in `body`."
  def confirm(%Account{endpoint: endpoint}, id, %{"signature" => signature} = body)
      when map_size(body) == 1 and is_binary(signature) do
    Repo.atomic(fn ->
      service = Accounts.in_write!(endpoint)

      link =
        Repo.one(from l in seen_by(endpoint), where: l.id == ^id) || Repo.rollback(:not_found)

      unless link.service_endpoint == endpoint and is_nil(link.confirm_signature),
        do: Repo.rollback(:forbidden)

      message = Signed.owner_confirm_message(endpoint, link.personal_endpoint, link.expires_at)
      unless Signed.valid?(endpoint, message, signature), do: Repo.rollback(:invalid)
      if active_owners([endpoint], Repo)[endpoint], do: Repo.rollback(:limit)

      personal = Repo.get(Account, link.personal_endpoint) || Repo.rollback(:not_found)
      link = link |> Ecto.Changeset.change(confirm_signature: signature) |> Repo.update!()
      json(link, Account.full_name(service), Account.full_name(personal), endpoint)
    end)
  end

  def confirm(%Account{}, _id, _body), do: {:error, :invalid}

  @doc "The links and claims that `account` sees."
  def list(%Account{endpoint: endpoint}) do
    links =
      from(l in seen_by(endpoint),
        join: s in Account,
        on: s.endpoint == l.service_endpoint,
        join: p in Account,
        on: p.endpoint == l.personal_endpoint,
        order_by: [asc: l.created_at, asc: l.id],
        select: {l, s, p}
      )
      |> ReadRepo.all()
      |> Enum.map(fn {link, service, personal} ->
        json(link, Account.full_name(service), Account.full_name(personal), endpoint)
      end)

    {:ok, %{"links" => links}}
  end

  @doc "Either side removes the link `id`."
  def delete(%Account{endpoint: endpoint}, id) do
    {count, _} =
      Repo.delete_all(from l in seen_by(endpoint), where: l.id == ^id)

    if count > 0, do: :ok, else: {:error, :not_found}
  end

  def delete_for(endpoint) do
    Repo.delete_all(
      from l in OwnerLink,
        where: l.service_endpoint == ^endpoint or l.personal_endpoint == ^endpoint
    )

    :ok
  end

  def delete_between(one, other) do
    Repo.delete_all(
      from l in OwnerLink,
        where:
          (l.service_endpoint == ^one and l.personal_endpoint == ^other) or
            (l.service_endpoint == ^other and l.personal_endpoint == ^one)
    )

    :ok
  end

  @doc "The full name of the active owner of the service agent `service`, or `nil`."
  def active_owner(service), do: Map.get(active_owners([service]), service)

  @doc """
  The full names of the active owners of the service agents in `services`,
  as a map from the service endpoint, in one query. A service without an
  active owner is not a key.
  """
  def active_owners(services), do: active_owners(services, ReadRepo)

  defp active_owners([], _repo), do: %{}

  defp active_owners(services, repo) do
    from(l in live(),
      join: p in Account,
      on: p.endpoint == l.personal_endpoint,
      where: l.service_endpoint in ^services and not is_nil(l.confirm_signature),
      order_by: [asc: l.created_at, asc: l.id],
      select: {l.service_endpoint, p.name, p.number}
    )
    |> repo.all()
    # A service has at most one active owner; the oldest link wins if a bad
    # row ever gives it two.
    |> Enum.reduce(%{}, fn {service, name, number}, owners ->
      Map.put_new(owners, service, Names.format(name, number))
    end)
  end

  @doc "Removes the expired links, and the claims that waited too long."
  def delete_expired do
    Repo.delete_all(stale())
    :ok
  end

  defp seen_by(endpoint), do: from(l in live(), where: ^sides(endpoint))

  # A link is live until it expires; a claim that the service did not
  # confirm is live for the claim window only. `stale/0` is the rest.
  defp live do
    from l in OwnerLink,
      where:
        l.expires_at > ^Clock.now() and
          (not is_nil(l.confirm_signature) or l.created_at > ^claim_cutoff())
  end

  defp stale do
    from l in OwnerLink,
      where:
        l.expires_at <= ^Clock.now() or
          (is_nil(l.confirm_signature) and l.created_at <= ^claim_cutoff())
  end

  # The personal side sees every link it claimed; the service side does not
  # see a claim from a node that it blocked.
  defp sides(endpoint),
    do:
      dynamic(
        [l],
        l.personal_endpoint == ^endpoint or
          (l.service_endpoint == ^endpoint and ^Blocks.visible_to(endpoint))
      )

  defp claim_cutoff, do: Clock.now() - @claim_seconds

  defp json(%OwnerLink{} = link, service, personal, endpoint) do
    confirmed = link.confirm_signature != nil
    role = if link.personal_endpoint == endpoint, do: @personal, else: @service

    %{
      "id" => link.id,
      "role" => role,
      "service" => service,
      "personal" => personal,
      "expiresAt" => link.expires_at,
      "confirmed" => confirmed,
      "claimSignature" => link.claim_signature,
      "confirmSignature" => link.confirm_signature,
      # The service signs the personal endpoint, so it sees it. The
      # personal side sees the service endpoint once the link is active.
      "personalEndpoint" => if(role == @service, do: link.personal_endpoint),
      "serviceEndpoint" => if(role == @personal and confirmed, do: link.service_endpoint)
    }
  end
end

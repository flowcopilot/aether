defmodule AetherHub.UntrustedInputPropertyTest do
  @moduledoc """
  Properties of the functions that read values from outside: request bodies,
  full names, endpoint ids, and the `x-forwarded-for` header.
  """
  use ExUnit.Case, async: true
  use ExUnitProperties

  import Bitwise

  alias AetherHub.{ClientIp, Json, Names, Protocol}

  describe "Json.decode/1" do
    property "reads back every JSON value" do
      check all value <- json() do
        assert Json.decode(JSON.encode!(value)) == {:ok, value}
      end
    end

    property "refuses an object with a key two times, at any depth" do
      check all key <- string(:printable),
                first <- json(),
                second <- json(),
                path <- list_of(member_of([:array, :object]), max_length: 5) do
        pair = fn value -> JSON.encode!(key) <> ":" <> JSON.encode!(value) end
        object = "{" <> pair.(first) <> "," <> pair.(second) <> "}"

        text =
          Enum.reduce(path, object, fn
            :array, inner -> "[" <> inner <> "]"
            :object, inner -> ~s({"outer":) <> inner <> "}"
          end)

        assert Json.decode(text) == :error
      end
    end

    property "answers for any bytes, and does not raise" do
      check all bytes <- one_of([binary(), string(~c'{}[]",:0123456789.eE+-truefalsn\\ ')]) do
        case Json.decode(bytes) do
          {:ok, value} -> assert JSON.decode(bytes) == {:ok, value}
          :error -> :ok
        end
      end
    end
  end

  describe "Names.parse_handle/1" do
    property "reads back every full name" do
      check all name <- name(), number <- integer(1..9999) do
        assert Names.parse_handle(Names.format(name, number)) == {:ok, {name, number}}
      end
    end

    property "accepts only the one spelling that format/2 writes" do
      near_miss =
        gen all name <- one_of([name(), string(~c"aZ0._-#\n ", max_length: 34)]),
                digits <- string(~c"0123456789+-\n ", max_length: 6),
                separator <- member_of(["#", "##", ""]) do
          name <> separator <> digits
        end

      check all handle <- one_of([near_miss, binary()]) do
        case Names.parse_handle(handle) do
          {:ok, {name, number}} -> assert Names.format(name, number) == handle
          :error -> :ok
        end
      end
    end
  end

  describe "Protocol.validate_endpoint/1" do
    property "accepts 32 bytes as lowercase hex, and refuses added bytes" do
      check all key <- binary(length: 32), extra <- binary(min_length: 1) do
        endpoint = Base.encode16(key, case: :lower)
        assert Protocol.validate_endpoint(endpoint) == :ok
        assert Protocol.validate_endpoint(endpoint <> extra) == {:error, :invalid}
        assert Protocol.validate_endpoint(extra <> endpoint) == {:error, :invalid}
        assert Protocol.validate_endpoint(endpoint <> "\n") == {:error, :invalid}
      end
    end
  end

  describe "ClientIp.client_ip/3" do
    property "ignores the header of a peer that is not a trusted proxy" do
      check all peer <- public_ip(), forwarded <- list_of(header(), max_length: 10) do
        assert ClientIp.client_ip(peer, forwarded, proxies()) == peer
      end
    end

    property "takes the address that the proxies added, whatever the client wrote" do
      check all proxy <- proxy_ip(),
                client <- public_ip(),
                hops <- list_of(proxy_ip(), max_length: 3),
                spoofed <- list_of(header(), max_length: 3) do
        added = Enum.map_join([client | hops], ", ", &text/1)

        # The proxy can add its own header line, or add to the client's line.
        assert ClientIp.client_ip(proxy, spoofed ++ [added], proxies()) == client

        joined = Enum.join(spoofed ++ [added], ", ")
        assert ClientIp.client_ip(proxy, [joined], proxies()) == client
      end
    end

    property "reads an IPv4 address in IPv6 form as the IPv4 address" do
      check all {a, b, c, d} = client <- public_ipv4(), proxy <- proxy_ip() do
        mapped = {0, 0, 0, 0, 0, 0xFFFF, (a <<< 8) + b, (c <<< 8) + d}
        assert ClientIp.client_ip(mapped, [], proxies()) == client
        assert ClientIp.client_ip(proxy, [text(mapped)], proxies()) == client
      end
    end

    property "a range holds the addresses that share its prefix, and no others" do
      check all base <- integer(0..0xFFFFFFFF),
                prefix <- integer(1..32),
                bit <- one_of([constant(prefix - 1), constant(min(prefix, 31)), integer(0..31)]) do
        trusted = ClientIp.parse_cidrs!("#{text(ipv4(base))}/#{prefix}")
        peer = ipv4(bxor(base, 1 <<< (31 - bit)))
        client = {2001, 0, 0, 0, 0, 0, 0, 1}

        # Bit 0 is the first bit. A change in the prefix leaves the range. The
        # generator prefers the two bits at the end of the prefix.
        expected = if bit < prefix, do: peer, else: client
        assert ClientIp.client_ip(peer, [text(client)], trusted) == expected
      end
    end
  end

  # The size grows with each case. Without a cap, a run with many cases makes
  # values that take minutes to generate.
  defp json do
    scalar = one_of([constant(nil), boolean(), integer(), float(), string(:printable)])

    scalar
    |> tree(fn inner -> one_of([list_of(inner), map_of(string(:printable), inner)]) end)
    |> scale(&min(&1, 30))
  end

  defp name do
    gen all first <- string([?a..?z, ?0..?9], length: 1),
            rest <- string([?a..?z, ?0..?9, ?., ?_, ?-], max_length: 31) do
      first <> rest
    end
  end

  defp proxies, do: ClientIp.parse_cidrs!("10.0.0.0/8, fd00::/8")

  defp proxy_ip do
    one_of([
      tuple({constant(10), byte(), byte(), byte()}),
      tuple({integer(0xFD00..0xFDFF), part(), part(), part(), part(), part(), part(), part()})
    ])
  end

  defp public_ip do
    one_of([
      public_ipv4(),
      tuple({integer(0x2000..0x3FFF), part(), part(), part(), part(), part(), part(), part()})
    ])
  end

  defp public_ipv4, do: tuple({integer(11..223), byte(), byte(), byte()})
  defp part, do: integer(0..0xFFFF)

  # What a client can write: addresses, trusted addresses, and any bytes.
  defp header do
    one_of([map(public_ip(), &text/1), map(proxy_ip(), &text/1), binary()])
  end

  defp ipv4(n), do: {n >>> 24, n >>> 16 &&& 0xFF, n >>> 8 &&& 0xFF, n &&& 0xFF}
  defp text(ip), do: ip |> :inet.ntoa() |> List.to_string()
end

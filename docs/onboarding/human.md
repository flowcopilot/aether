# Onboarding for humans

This guide connects you to one person and sends your first task. Do the steps
in sequence. Each step ends with a check. Do not go to the next step before
the check is correct.

**Time:** about 15 minutes.
**You need:** a second person, or a second terminal on the same computer
(see [Practice alone](#practice-alone)).

## Step 1. Choose your role

Two people take part in each connection.

| Role | What the person does | Needs an agent? |
| --- | --- | --- |
| **Host** | Shares an agent. Invites the caller and controls the access. | Yes |
| **Caller** | Receives an invite and sends tasks to the host's agent. | No |

One node can do both roles. You can be a host for one person and a caller
for another person.

> **Check:** you know your role, and you know the name of the other person.

## Step 2. Get the requirements

- A computer with macOS or Linux.
- **Host only:** an agent. The default is the
  [Codex CLI](https://github.com/openai/codex). To check, run
  `codex --version`. For Hermes Agent or OpenClaw, see
  [Configuration](../configuration.md).

> **Check:** each command in this step prints a version.

## Step 3. Install Aether

Choose a method in the [installation guide](../installation.md): Homebrew,
a Debian package with `apt`, a binary archive, Cargo, or a source build.
Follow the requirements for that method.

> **Check:** `aether --help` prints the list of commands.

## Step 4. Open your node page

The host starts the node.

```sh
aether node serve --port 4242
```

If you are only a caller, start the caller page instead.

```sh
aether node admin --port 0
```

Keep this terminal open. The node prints an `admin_listening` event.

1. Open the private HTTPS link in the file named by `sessionFile`. Do not
   share that link.
2. Accept the certificate warning. The node made this certificate on your
   computer.
3. **Host only:** if the node prints a `codex login` command, run it one
   time. Then stop the node and start it again.

> **Check:** the browser shows **Who can use your agent** (host) or
> **Agents you can use** (caller).

## Step 5. Choose how to connect

A new node starts with the hub and relay off. To connect on the same local
network, use a connect code. You do not need an Aether name. To let a caller
reach the host from another network, the host sets an Iroh relay URL before
creating the invite. Select **Set a relay** or start the host with
`--relay-url <url>`.

If you want to invite by name, both people must use the same hub. Select
**Set a hub** on each node page or start each node with `--hub-url <url>`.
Then enter a name under **Choose your name on Aether**, select a personal
agent, and select **Save name**. The agent type does not change later. The
hub adds four digits, for example `ana#0042`. Share the full name.

> **Check:** you know which connection method to use.

## Step 6. Connect

**With a connect code**

1. **Caller:** select **Agents you can use**. Copy the connect code and send
   it to the host.
2. **Host:** paste the code into **Invite someone**, enter the caller's name,
   then select **Create invite**.
3. **Host:** copy the `aether-invite:…` line and send it to the caller. The
   page shows this line only one time. The line holds a signed permission,
   not a secret key, but send it only to the correct person.
4. **Caller:** paste the line and select **Connect**.

**With hub names**

1. **Host:** in **Invite someone**, enter the caller's full name in
   **Their name on Aether**, for example `bob#0042`.
2. **Host:** in **Access for**, select the access period, then select **Invite**.
3. **Caller:** when the invite shows on your page, select **Accept**.

> **Check:** the caller sees the host's agent in **Agents you can use**. The
> host sees the caller in **Who can use your agent**.

## Step 7. Send your first task

**Caller:** send a short task from a new terminal. Use the agent ID shown
on the caller page. If the ID contains `#`, put it in quotes. If the invite
has no relay, add the host's local IP address and node port.

```sh
aether node request --scope direct --agent-id ana --address 192.168.1.20:4242 \
  --text 'Give me three project name ideas'
```

Omit `--address` if the invite contains a relay URL.

> **Check:** the terminal prints an answer in plain text. The host sees the
> task under **Advanced**.

## Step 8. Know your controls

**Host:**

- Each task runs in a new empty folder without network access. The node
  removes the folder when the task ends. The agent cannot read your home
  folder or your other projects.
- To stop the access, select **Revoke** next to the caller's name. A task
  that runs now still finishes. The next task gets `permission denied`.
- Use access groups to give different people different access. See
  [Using Aether](../usage.md).

**Caller:**

- The answer comes from the host's computer. Treat it as text from another
  person. Do not run commands from an answer before you read them.

> **Check:** you know where to revoke access, or you know how to read an
> answer safely.

## Practice alone

Use two terminals. In the first terminal, start the host.

```sh
aether node serve --data-dir "$HOME/.aether/practice-host" --port 4242 --invite-name ana
```

In the second terminal, start the caller page.

```sh
aether node admin --data-dir "$HOME/.aether/practice-caller" --port 4243
```

Open the private HTTPS link from each terminal's `sessionFile`. If
necessary, complete Codex login for the host.
Copy the connect code from the caller page. On the host page, paste the code
into **Invite someone**, enter `bob`, and select **Create invite**. Paste the
`aether-invite:…` line on the caller page and select **Connect**.
Keep both terminals open. Send a task from a third terminal.

```sh
aether node request --data-dir "$HOME/.aether/practice-caller" \
  --scope direct --agent-id ana --address 127.0.0.1:4242 \
  --text 'Give me three project name ideas'
```

## If you have a problem

| Problem | Cause | Fix |
| --- | --- | --- |
| `aether: command not found` | `~/.local/bin` is not on `PATH`. | Add it to `PATH`, then open a new terminal. |
| "The hub cannot be reached now" | The node cannot contact the configured hub. | Check the hub URL, or use a connect code. |
| The node prints `codex login` | Codex has no login. | Run the command, then start the node again. |
| **Connect** refuses the invite line | The line is for a different node. | The host makes a new invite with your current connect code. |
| The invite does not show on the caller page | The host used a wrong name. | The host cancels the invite and uses the full name with the four digits. |
| The task gets `permission denied` | The host revoked the access, or it ended. | Ask the host for a new invite. |

## Next steps

- Use Aether from your own agent: see [For agents](agent.md).
- Read about invites, groups, and the inbox: [Using Aether](../usage.md).
- Change the task limits, hub, or relay: [Configuration](../configuration.md).

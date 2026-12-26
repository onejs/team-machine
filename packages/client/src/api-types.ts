// Generated from the Team Machine daemon. Run bun run --cwd packages/client generate.

export interface paths {
    "/api/accounts": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["accounts_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/agents": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** effective canonical agents for a repo context; project definitions override same-named globals */
        get: operations["agents_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/attachments": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["upload_attachment_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/attachments/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["attachment_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/config": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["config_status_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/config/speech": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put: operations["speech_config_save_handler"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/context/deploy": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** applies a signed context bundle locally or routes it to a paired peer */
        post: operations["context_deploy_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/fleet/waits-open": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["fleet_waits_open_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/inbox": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["inbox_list"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/inbox/answer": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["inbox_answer_http_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/inbox/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["inbox_item_get"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/local-servers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/local-servers` — the most recent scan (cached). */
        get: operations["local_servers_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/local-servers/scan": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** `POST /api/local-servers/scan` — force a fresh scan, update the cache. */
        post: operations["local_servers_scan_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * `GET /api/machines` — a coordinator's direct federation view, or the
         *     signed cloud fleet on a participant that cannot own peer sockets.
         */
        get: operations["machines_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines/{id}/account-credential": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["machine_account_credential_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines/{id}/agent-start": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Start a global agent on the machine that runs it, clearing a recorded stop
         *     so its restart policy applies again. Routed like [`machine_agent_stop_handler`].
         */
        post: operations["machine_agent_start_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines/{id}/agent-stop": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * Stop a global agent on the machine that runs it and record the stop, so its
         *     restart policy leaves it down. The addressed machine applies it: this daemon,
         *     or that machine through the fleet command carrier. A network agent's
         *     decision belongs to the network host alone.
         */
        post: operations["machine_agent_stop_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines/{id}/launch-lookup": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["machine_launch_lookup_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines/{id}/restart-daemon": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/machines/{id}/restart-daemon` — ask a connected peer to restart
         *     its launchd-managed daemon after it has acknowledged the request.
         */
        post: operations["machine_restart_daemon_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines/{id}/spawn": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/machines/{id}/spawn` — ask a connected peer to spawn a new
         *     local agent and return its new session id. The CLI
         *     `tm _session --machine <id>` calls this against the coordinator.
         */
        post: operations["machine_spawn_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/machines/{id}/update-binary": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/machines/{id}/update-binary` pushes a replacement `tm`
         *     binary over the authenticated federation channel, then restart the peer's
         *     daemon so it re-execs the new binary.
         */
        post: operations["machine_update_binary_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/messenger/accounts/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete: operations["messenger_account_remove_handler"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/messenger/accounts/{id}/binding": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["messenger_account_binding_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/messenger/accounts/{id}/inbound": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["messenger_account_inbound_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/messenger/accounts/{id}/post": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["messenger_account_post_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/messenger/accounts/{id}/react": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["messenger_account_react_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/messenger/telegram/setups": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["messenger_telegram_setup_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/messenger/telegram/setups/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["messenger_telegram_setup_status_handler"];
        put?: never;
        post?: never;
        delete: operations["messenger_telegram_setup_cancel_handler"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/network/invite": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/network/invite` — mint a one-shot pairing token. The CLI
         *     `tm machine network invite` calls this against the running coordinator
         *     (the `PairTokenStore` lives in-process).
         */
        post: operations["network_invite_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/network/kick": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/network/kick` — revoke a peer: drop its `peers/` record +
         *     cursor, and send a `kick` frame if it is currently connected.
         */
        post: operations["network_kick_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/network/rename": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/network/rename` — relabel a paired peer. Peer labels are
         *     coordinator-authoritative (a peer can't rename itself behind the operator),
         *     so this updates durable config, the peer-record snapshot, and live fanout;
         *     the Zero `machine` table follows on the next reconcile tick.
         */
        post: operations["network_rename_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/projects": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/projects` — the derived project inventory. */
        get: operations["projects_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/projects/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/projects/{id}` — one project + its `active_server_count`. */
        get: operations["project_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/projects/{id}/servers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/projects/{id}/servers` — discovered servers for the project. */
        get: operations["project_servers_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/projects/{id}/sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/projects/{id}/sessions` — sessions grouped under the project. */
        get: operations["project_sessions_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/projects/{id}/worktrees": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/projects/{id}/worktrees` — derived worktree sidebar inventory. */
        get: operations["project_worktrees_handler"];
        put?: never;
        /** `POST /api/projects/{id}/worktrees` — create a local task worktree. */
        post: operations["project_worktree_create_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/runners": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["runners_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/scopes": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["scopes_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["sessions_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["session_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/agent": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["agent_adoption_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/answer": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["answer_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/changes": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["changes_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/chunks": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["chunks_handler"];
        put?: never;
        post: operations["chunks_write_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/command": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["command_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/commits": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Commits attributed to the session. */
        get: operations["session_commits_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/context": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["context_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/continue": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["continue_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/detach": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["detach_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/diff": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["diff_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/export": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["conversation_export_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/git": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Live uncommitted files and attributed commits for one session plus its
         *     transitive worker children. This is one cached read (10s TTL,
         *     stale-while-revalidate) because asking every child separately repeats the
         *     same commit lookup and scales poorly for a coordinator with a large
         *     fan-out, and because `git status` in a large checkout must not run per
         *     render.
         */
        get: operations["session_git_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/handoff": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["handoff_prompt_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/input": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["input_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/interrupt": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["interrupt_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/move-to-machine": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["move_to_machine_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/organize": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Reparent one session under another through the coordinator's serialized ancestry/write lock. */
        post: operations["organize_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/output": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["output_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/respawn": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/sessions/{id}/respawn` launches an exact replacement from the
         *     recorded request in the daemon's login context. The original remains live
         *     until the replacement reaches an input-ready prompt.
         */
        post: operations["respawn_session_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/respawn-abandon": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/sessions/{id}/respawn-abandon` retires one unsettled respawn
         *     request whose executor is gone, on the machine that owns its receipt.
         */
        post: operations["respawn_abandon_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/respawn-settle": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["respawn_settle_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/secrets/{secret_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** a value `tm app secret --show` keeps on its machine. never redacted: the owner asked to see exactly this. `no-store` keeps it out of every cache. */
        get: operations["shown_secret_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/send": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["send_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/servers": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/sessions/{id}/servers` — servers for the session's project. */
        get: operations["session_servers_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/settings": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["session_settings_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/slug": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["slug_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/source": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Resolve a tapped summary segment back to its source — the rendered
         *     transcript lines it was drawn from, or the `activity.*` events in a
         *     seq range. Degrades gracefully: an out-of-range request clamps rather
         *     than errors.
         */
        get: operations["source_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/stop": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["stop_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/terminal": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["terminal_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/terminal/diag": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Read-only counters for the daemon-owned terminal lens. This is intentionally
         *     passive: it observes the current parser/fanout path without attaching a
         *     viewport or resizing the worker PTY.
         */
        get: operations["terminal_diag_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/timeline": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * `GET /api/sessions/{id}/timeline` — the atomic ordered chat timeline
         *     (`plans/chat-overhaul.md` §3.1). Fold `events.jsonl` in raw line order.
         *     A bounded window carries updates to its existing activity groups.
         */
        get: operations["timeline_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/transcript": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * Rendered (denoised, harness-aware) transcript lens.
         *     `since` is a line cursor so a polling client resumes where it left off,
         *     mirroring the cursor-as-resume model the WS surface uses.
         */
        get: operations["transcript_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/transcript-detail": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["transcript_detail_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/turns": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["turns_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/workflow-runs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["workflow_start_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sessions/{id}/workflow-runs/{run_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["workflow_run_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/share": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * `GET /api/share` — the mobile share grid: sites as url items, workspace files
         *     and folders from active projects, plus live sessions.
         */
        get: operations["share_handler"];
        put?: never;
        post: operations["share_url"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/sites": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * `GET /api/sites` — browsable dev servers exposed by live sessions or
         *     auto-exposed from configured common dev ports. Distinct from
         *     `/api/local-servers`, which is raw machine-wide discovery.
         */
        get: operations["sites_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/spawn": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["local_spawn_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/spawn/inventory": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * `GET /api/spawn/inventory` — accepted local spawns still preparing or
         *     launching, tokened or not, before any session record exists.
         * @description The envelope names its own coverage and daemon identity/start, so an
         *     empty `spawns` list reads as "no tracked active spawns", never as proof
         *     nothing is launching: memory-only since `tracking_since_ms`, no
         *     retroactive coverage of older binaries or pre-start launches, and an
         *     explicit 503 instead of a silent truncation past the bound. a listed spawn
         *     is still active; await its completion instead of relaunching. an absent
         *     spawn may never have reached the daemon or may already have settled.
         *     tokened launches may have a receipt (`show launch-token`); untokened
         *     launches and early refusals need not leave one.
         */
        get: operations["spawn_inventory_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/task-lane-sync": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Queue a lane sync to publish saved task changes. */
        post: operations["task_lane_sync_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/task-updates": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Apply one update patch across several task ids under one write deadline. */
        post: operations["task_batch_update_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/tasks": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** List reconciled file-backend tasks with optional CLI lane filters. */
        get: operations["tasks_list_handler"];
        put?: never;
        /** `POST /api/tasks` — create a task; returns the full record (id included). */
        post: operations["task_create_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/tasks/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** Read a single merged task using project-then-global lane precedence. */
        get: operations["task_get_handler"];
        put?: never;
        /** `POST /api/tasks/{id}` — update a task (status/title/body/assignees/claim). */
        post: operations["task_update_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/tasks/{id}/link": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/tasks/{id}/link` — attach or remove session/commit provenance.
         *     A caller `cwd` opts into CLI semantics: caller project-lane lookup, many
         *     sessions and commits (and commit unlinks) in one request, full-record response.
         */
        post: operations["task_link_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/tasks/{id}/publish": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** Push a task's refs and wait for origin acknowledgement. */
        post: operations["task_publish_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/tasks/{id}/wait": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["task_wait"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/version": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["version"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/voice/transcribe": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["voice_transcribe_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/worktrees/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/worktrees/{id}` — one derived worktree record. */
        get: operations["worktree_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/worktrees/{id}/diff": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/worktrees/{id}/diff` — working-tree diff for one tree. */
        get: operations["worktree_diff_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/worktrees/{id}/git": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /**
         * `GET /api/worktrees/{id}/git` — status, upstream divergence, and recent
         *     commit history for the selected worktree.
         */
        get: operations["worktree_git_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/worktrees/{id}/sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** `GET /api/worktrees/{id}/sessions` — sessions grouped under one tree. */
        get: operations["worktree_sessions_handler"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/worktrees/{id}/spawn": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /api/worktrees/{id}/spawn` — spawn inside the resolved tree path.
         *     Local trees spawn on this daemon; peer-owned trees route over federation.
         */
        post: operations["worktree_spawn_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/health": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["health"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/pair/{token}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /**
         * `POST /pair/<token>` — coordinator-side one-shot pairing. The joining
         *     machine sends its Ed25519 identity plus an X25519 public key bound to the
         *     signed invite transcript; on success it gets bearer and public pending
         *     enrollment metadata.
         */
        post: operations["pair_handler"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
}
export type webhooks = Record<string, never>;
export interface components {
    schemas: {
        AccountIdentity: {
            email?: string | null;
            account_id?: string | null;
            subject?: string | null;
        };
        AccountModelQuotaRefusal: {
            model?: string | null;
            /** Format: int64 */
            observed_at_ms: number;
            /** Format: int64 */
            reset_at_ms?: number | null;
        };
        AccountProviderResponse: {
            provider: string;
            active_account?: string | null;
            default_account?: string | null;
            accounts: components["schemas"]["AccountStatusView"][];
        };
        /** @enum {string} */
        AccountRoutingStrategy: "fixed" | "preferred_then_fallback" | "round_robin" | "least_used" | "manual";
        /** @enum {string} */
        AccountStatus: "active" | "credits" | "low" | "rate_limited" | "quota_exceeded" | "paused" | "signed_out" | "unknown";
        AccountStatusSnapshot: {
            provider: string;
            account: string;
            status?: components["schemas"]["AccountStatus"];
            identity?: null | components["schemas"]["AccountIdentity"];
            /** Format: double */
            available_primary_percent?: number | null;
            /** Format: double */
            available_secondary_percent?: number | null;
            /** @description per-model weekly windows keyed by the provider's label; the headline percentages say nothing about them. */
            available_model_week_percent?: {
                [key: string]: number;
            };
            /**
             * Format: double
             * @description codex keeps serving from credits after the window hits 0%, so a used-up window with a balance is billing, not stopped.
             */
            credits_balance?: number | null;
            /** Format: int64 */
            available_usage_resets?: number | null;
            /**
             * @description explicit codex permission to use included quota, with nonempty windows
             *     and no independent limit. percentages alone cannot answer a refusal.
             */
            subscription_usage_allowed?: boolean | null;
            /** Format: int64 */
            primary_reset_at_ms?: number | null;
            /** Format: int64 */
            secondary_reset_at_ms?: number | null;
            /**
             * Format: int64
             * @description weekly window length, which model selection needs to turn a used fraction into a burn rate.
             */
            secondary_window_ms?: number | null;
            /** Format: int64 */
            reset_at_ms?: number | null;
            /** Format: int64 */
            last_checked_ms?: number | null;
            /** Format: int64 */
            last_success_ms?: number | null;
            last_error?: string | null;
            source?: string | null;
        };
        AccountStatusView: components["schemas"]["AccountStatusSnapshot"] & {
            /** Format: double */
            primary_used_percent?: number | null;
            /** Format: double */
            secondary_used_percent?: number | null;
            signed_in?: boolean | null;
            model_quota_refusals?: components["schemas"]["AccountModelQuotaRefusal"][];
            disabled_agents?: string[];
        };
        AccountsResponse: {
            providers: components["schemas"]["AccountProviderResponse"][];
        };
        ActionActor: {
            actor_kind: components["schemas"]["ActorKind"];
            id: string;
            machine_id?: string | null;
            label?: string | null;
            /** @enum {string} */
            kind: "principal";
        } | {
            component: string;
            machine_id?: string | null;
            /** @enum {string} */
            kind: "system";
        } | {
            source: string;
            signal?: string | null;
            /** @enum {string} */
            kind: "external";
        };
        ActionCause: {
            reason?: string | null;
            /** @enum {string} */
            type: "direct";
        } | {
            ancestor_id: string;
            root_actor: components["schemas"]["ActionActor"];
            reason?: string | null;
            /** @enum {string} */
            type: "cascade";
        } | {
            /** Format: int64 */
            idle_duration_ms: number;
            /** @enum {string} */
            type: "idle_timeout";
        } | {
            /** Format: int64 */
            grace_ms: number;
            /** @enum {string} */
            type: "terminal_closed";
        } | {
            /** @enum {string} */
            type: "orphan_reaper";
        } | {
            signal: string;
            /** @enum {string} */
            type: "external_signal";
        } | {
            /** Format: int32 */
            exit_code: number;
            /** @enum {string} */
            type: "process_exit";
        } | {
            /** @enum {string} */
            type: "unknown";
        };
        /** @description a semantic activity event decoded above the raw PTY stream; `type`-tagged so the wire form is `activity.tool_call` etc., carried inside [`Event::Activity`] in `events.jsonl`. */
        Activity: {
            /** @description native identity shared by the running and done edges. */
            call_id?: string | null;
            tool: string;
            args_preview: string;
            status: components["schemas"]["ToolStatus"];
            result?: null | components["schemas"]["ToolResult"];
            /** @enum {string} */
            type: "tool_call";
        } | {
            text: string;
            model?: string | null;
            /**
             * @description Effective reasoning effort reported for this turn. Codex exposes it
             *     in `turn_context.effort`; other harnesses currently leave it absent.
             */
            effort?: string | null;
            /** @enum {string} */
            type: "assistant_message";
        } | (components["schemas"]["ModelUsage"] & {
            /**
             * @description stable provider identity for deduplicating transcript rows that
             *     describe separate content blocks from the same model invocation.
             */
            provider_message_id?: string | null;
        } & {
            /** @enum {string} */
            type: "model_usage";
        }) | {
            prompt: string;
            options?: components["schemas"]["QuestionOption"][] | null;
            approval?: boolean;
            /** @enum {string} */
            type: "question";
        } | {
            text: string;
            session_id?: string | null;
            message_id?: string | null;
            /** @enum {string} */
            type: "user_message";
        } | {
            path: string;
            change: components["schemas"]["FileChangeKind"];
            diff?: string | null;
            /** Format: int64 */
            additions?: number | null;
            /** Format: int64 */
            deletions?: number | null;
            tool_call_id?: string | null;
            session_id?: string | null;
            /** @enum {string} */
            type: "file_change";
        } | {
            message: string;
            /** @enum {string} */
            type: "account_quota_refusal";
        } | {
            steps: components["schemas"]["PlanStep"][];
            /** @enum {string} */
            type: "plan";
        } | {
            session_id: string;
            files: components["schemas"]["FileDiffSummary"][];
            /** @enum {string} */
            type: "session_diff";
        };
        ActivityGroupSummaryCounts: {
            run: number;
            edit: number;
            read: number;
            search: number;
            fetch: number;
            todo: number;
            wait?: number;
            notice?: number;
            other: number;
            failed: number;
        };
        Actor: {
            /** Format: int32 */
            claim_version: number;
            large_model?: boolean;
            kind: components["schemas"]["ActorKind"];
            id: string;
            grants: components["schemas"]["ActorGrant"][];
            /** Format: int64 */
            issued_at_ms: number;
            /** Format: int64 */
            expires_at_ms: number;
            machine_id?: string | null;
            project_id?: string | null;
            permission_profile?: string | null;
            parent_id?: string | null;
            /** @description durable reply source derived from the verified local exec-shell record. */
            reply_source_session?: string | null;
            team_run_id?: string | null;
        };
        ActorGrant: {
            action: string;
            scope: components["schemas"]["PermissionScope"];
        };
        /** @enum {string} */
        ActorKind: "local_cli" | "human_device" | "agent_session" | "service";
        AgentAdoptionRequest: {
            agent: string;
        };
        AgentAdoptionResult: {
            session: string;
            agent: string;
            permissions: string;
        };
        AgentCatalog: {
            execution_local_label?: string | null;
            execution_targets?: components["schemas"]["CatalogEntry"][];
            /** Format: int32 */
            schema?: number;
            revision: string;
            runners: components["schemas"]["PublicRunnerCatalog"];
            /** @description launch readiness for each configured model, evaluated on the owning machine. */
            runner_model_availability?: {
                [key: string]: {
                    [key: string]: string | null;
                };
            };
            /** @description fixed account bindings that this machine cannot resolve or sign in. */
            provider_account_refusals?: {
                [key: string]: {
                    [key: string]: string;
                };
            };
            provider_capabilities?: components["schemas"]["ProviderCapabilityCatalog"];
            agents: components["schemas"]["AgentCatalogEntry"][];
            /**
             * @description Runner groups in configured order. A caller picks one of these to select
             *     a runner by capability instead of by name.
             */
            groups: components["schemas"]["PublicRunnerGroup"][];
            effort_levels?: string[];
            /** @description The configured app dock (`presentation.dock` in fleet settings). */
            dock?: components["schemas"]["DockItem"][];
        };
        AgentCatalogEntry: {
            id: string;
            name: string;
            source: string;
            parent_profile_id?: string | null;
            description?: string | null;
            permissions: string;
            runners: string[];
            default_runner?: string | null;
            option_defaults: {
                [key: string]: components["schemas"]["OptionValue"];
            };
            lifecycle: components["schemas"]["AgentLifecycleCatalog"];
            presentation: components["schemas"]["AgentPresentationCatalog"];
            runtime: components["schemas"]["AgentRuntimeStatus"];
        };
        AgentCommand: {
            name: string;
            description?: string;
        };
        AgentControlRequest: {
            agent: string;
        };
        AgentLifecycleCatalog: {
            activation: string;
            placement: string;
            restart: string;
            idle_restart?: string | null;
            auto_reap: boolean;
            project_activity: boolean;
        };
        AgentPresentationCatalog: {
            label: string;
            icon?: string | null;
            create_session: boolean;
            pinned: boolean;
            parked?: boolean;
        };
        AgentRuntimeStatus: {
            running: boolean;
            session_ids: string[];
            /**
             * @description an explicit stop recorded on this machine: the reconciler will not
             *     restart it until someone starts it again.
             */
            stopped?: boolean;
        };
        /** @enum {string} */
        AlertTier: "subtle" | "strong";
        AnswerBody: {
            request_id?: string | null;
            /**
             * @description Free-form answer text (mutually exclusive with `option_index` and `option_label`).
             * @example blue
             */
            text?: string | null;
            /**
             * @description Zero-based index into the current `pending_question.options` array.
             * @example 0
             */
            option_index?: number | null;
            /**
             * @description Exact option label from the current `pending_question.options` array.
             * @example blue
             */
            option_label?: string | null;
            enter?: boolean;
        };
        /** @description a command an `approval` guard rule held for the owner (`crate::approval`); only a person answers it. */
        ApprovalRequest: {
            command: string;
            cwd: string;
        };
        ArtifactConfigOverrides: {
            profile?: string | null;
            destination?: string | null;
            capture_provider_raw?: boolean | null;
            sync_transformed?: null | components["schemas"]["ArtifactSyncMode"];
            sync_terminal?: null | components["schemas"]["ArtifactSyncMode"];
            sync_provider_raw?: null | components["schemas"]["ArtifactSyncMode"];
            sync_summaries?: null | components["schemas"]["ArtifactSyncMode"];
        };
        /** @enum {string} */
        ArtifactSyncMode: "off" | "final" | "debounced";
        AttachmentUploadResponse: {
            id: string;
            share_id: string;
            name?: string | null;
            mime_type: string;
            /** Format: int64 */
            size_bytes: number;
            path: string;
        };
        /** @description the person's Needs attention triage for this chat (see `ChatControls`) */
        AttentionSettings: {
            /** Format: int64 */
            attention_settled_ms?: number | null;
            /** Format: int64 */
            attention_snooze_until_ms?: number | null;
        };
        Binding: {
            id: string;
            adapter: string;
            config: unknown;
            state: unknown;
        };
        /**
         * @description One blocker a task names, as `tm task show` reports it. A blocker no lane
         *     holds has neither title nor status.
         */
        BlockerRow: {
            id: string;
            title?: string | null;
            status?: null | components["schemas"]["TaskStatus"];
        };
        /** @enum {string} */
        BudgetAction: "notify";
        BuildInfo: {
            git_sha: string;
            git_sha_short: string;
            git_dirty: boolean;
            origin_main_ancestor?: boolean;
            build_time: string;
            source_cwd: string;
        };
        CapabilityAttachments: {
            support: components["schemas"]["CapabilitySupport"];
            boundary?: string | null;
            reason?: string | null;
            requires?: string[];
            kinds?: string[];
            image_input?: string | null;
            /** Format: int64 */
            max_bytes?: number | null;
            /** Format: int64 */
            max_files?: number | null;
            transport?: string | null;
        };
        CapabilityAuth: {
            owner: string;
            account_provider?: string | null;
            credential_mode: string;
            login_surface: string;
            account_listing: string;
            session_account_binding: string;
        };
        CapabilityDegraded: {
            state: string;
            lost: string[];
            fallbacks: components["schemas"]["CapabilityFallback"][];
            ui_policy: string;
            raw_evidence_preserved: boolean;
        };
        CapabilityFact: {
            support: components["schemas"]["CapabilitySupport"];
            boundary?: string | null;
            reason?: string | null;
            requires?: string[];
        };
        CapabilityFallback: {
            operation: string;
            replacement: string;
            user_visible: boolean;
        };
        CapabilityHistory: {
            resume?: null | components["schemas"]["CapabilityFact"];
            fork?: null | components["schemas"]["CapabilityFact"];
            rewind?: null | components["schemas"]["CapabilityFact"];
            checkpoints?: null | components["schemas"]["CapabilityFact"];
        };
        CapabilityInput: {
            prompt?: null | components["schemas"]["CapabilityFact"];
            queue?: null | components["schemas"]["CapabilityFact"];
            steer?: null | components["schemas"]["CapabilityFact"];
            interrupt?: null | components["schemas"]["CapabilityFact"];
            answers?: null | components["schemas"]["CapabilityFact"];
            commands?: null | components["schemas"]["CapabilityFact"];
            terminal_input?: null | components["schemas"]["CapabilityFact"];
        };
        CapabilityMode: {
            id: string;
            label: string;
            approval_policy?: string | null;
            sandbox_ref?: string | null;
        };
        CapabilityModel: {
            id: string;
            label: string;
            /** Format: int64 */
            context_window?: number | null;
            reasoning?: null | components["schemas"]["CapabilityReasoning"];
            compatible_options?: {
                [key: string]: components["schemas"]["OptionValue"][];
            };
        };
        CapabilityModels: {
            discovery: string;
            entries: components["schemas"]["CapabilityModel"][];
            accepts_unknown_id: boolean;
            refresh: string;
        };
        CapabilityPermissions: {
            approval_requests?: null | components["schemas"]["CapabilityFact"];
            user_questions?: null | components["schemas"]["CapabilityFact"];
            modes?: components["schemas"]["CapabilityMode"][];
            mode_change?: string | null;
        };
        CapabilityProbe: {
            state: string;
            revision?: string | null;
            /** Format: int64 */
            expires_at_ms?: number | null;
        };
        CapabilityReasoning: {
            support: components["schemas"]["CapabilitySupport"];
            levels: string[];
            default?: string | null;
            per_model: boolean;
            live_update: string;
        };
        CapabilitySandbox: {
            support: components["schemas"]["CapabilitySupport"];
            boundary?: string | null;
            reason?: string | null;
            requires?: string[];
            modes?: string[];
            default?: string | null;
            change?: string | null;
        };
        /**
         * @description A descriptive capability result. Capabilities are not authorization and
         *     never contain the credential, endpoint, prompt, or tool payload that makes
         *     a capability usable.
         * @enum {string}
         */
        CapabilitySupport: "native" | "emulated" | "best_effort" | "unsupported" | "unknown";
        CapabilityTranscript: {
            event_fidelity: string;
            tool_calls: string;
            tool_results: string;
            reasoning: string;
            usage: string;
            raw_evidence: string;
        };
        CapabilityTransport: {
            kind: string;
            control_plane?: string | null;
            activity_source: string;
            long_lived: boolean;
            same_process_resume: boolean;
        };
        CarriedFile: {
            relative_path: string;
            content_base64: string;
        };
        CatalogEntry: {
            id: string;
            label: string;
            description?: string | null;
        };
        /** @description File mutation attributed to a turn. */
        Change: {
            /** Format: int64 */
            ts_ms: number;
            turn_id?: string | null;
            path: string;
            op: components["schemas"]["FileChangeKind"];
            /** Format: int64 */
            additions?: number | null;
            /** Format: int64 */
            deletions?: number | null;
            tool_call_id?: string | null;
            session_id?: string | null;
            diff?: string | null;
            source: string;
            confidence: components["schemas"]["Confidence"];
        };
        ChangeSet: {
            session_id: string;
            turn_id?: string | null;
            scope: components["schemas"]["ChangeSetScope"];
            base?: string | null;
            head?: string | null;
            files: components["schemas"]["ChangeSetFile"][];
        };
        ChangeSetFile: {
            path: string;
            status: components["schemas"]["ChangeStatus"];
            /** Format: int64 */
            additions: number;
            /** Format: int64 */
            deletions: number;
            patch?: string | null;
            patch_too_large?: boolean;
            source_activity_ids: string[];
            tool_call_id?: string | null;
            confidence: components["schemas"]["Confidence"];
        };
        /** @enum {string} */
        ChangeSetScope: "session" | "working_tree";
        /** @enum {string} */
        ChangeStatus: "modified" | "added" | "deleted" | "renamed" | "untracked" | "binary";
        ChatControls: {
            /** Format: int64 */
            throttle_ms?: number | null;
            next_wake?: boolean;
            restart_policy?: null | components["schemas"]["RestartPolicy"];
            final_updates?: boolean | null;
            /** Format: int64 */
            attention_settled_ms?: number | null;
            /** Format: int64 */
            attention_snooze_until_ms?: number | null;
        };
        ChunksResponse: {
            chunks: components["schemas"]["SummaryChunk"][];
            /**
             * Format: int64
             * @description raw event-log cursor reached by the returned condensed chunks.
             */
            next_seq: number;
        };
        ClientOp: {
            session: string;
            with_transcript?: boolean;
            summary_only?: boolean;
            skip_summary_replay?: boolean;
            /** Format: int64 */
            since_seq?: number;
            /** @enum {string} */
            op: "subscribe";
        } | {
            session: string;
            /** @enum {string} */
            op: "unsubscribe";
        } | {
            session: string;
            text: string;
            enter?: boolean;
            /** @enum {string} */
            op: "send";
        } | {
            session: string;
            text: string;
            enter?: boolean;
            /** @enum {string} */
            op: "command";
        } | {
            session: string;
            /** @description free-form answer text. exactly one of `text`, `option_index` or `option_label` must be present. */
            text?: string | null;
            option_index?: number | null;
            option_label?: string | null;
            enter?: boolean;
            /** @enum {string} */
            op: "answer";
        } | {
            session: string;
            viewport: components["schemas"]["Viewport"];
            history?: boolean;
            /** @description the attaching client is the one being looked at: it becomes the active viewer before the PTY is sized, so the first snapshot is at its width. */
            focus?: boolean;
            /** @enum {string} */
            op: "term.attach";
        } | {
            session: string;
            /** Format: int64 */
            until_offset: number;
            /** Format: int64 */
            max_bytes?: number;
            /** @enum {string} */
            op: "term.history";
        } | {
            session: string;
            stream_id: string;
            /** Format: int64 */
            input_seq: number;
            bytes_b64: string;
            /** @enum {string} */
            op: "term.input";
        } | {
            session: string;
            viewport: components["schemas"]["Viewport"];
            /** @enum {string} */
            op: "term.resize";
        } | {
            session: string;
            viewport: components["schemas"]["Viewport"];
            focus?: boolean;
            /** @enum {string} */
            op: "term.viewport";
        } | {
            session: string;
            /** @enum {string} */
            op: "term.focus";
        } | {
            session: string;
            /** @enum {string} */
            op: "term.detach";
        } | {
            /** @enum {string} */
            op: "ping";
        };
        CloudServiceSender: {
            actor: components["schemas"]["Actor"];
            target_machine: string;
            target_session: string;
            body_digest: string;
            proof: string;
        };
        CloudSpawnPrivilege: {
            /** Format: int32 */
            version: number;
            source_machine: string;
            target_machine: string;
            source_session: string;
            origin: components["schemas"]["PrivilegeOrigin"];
            /** Format: int64 */
            issued_at_ms: number;
            body_digest: string;
            proof: string;
        };
        CommandBody: {
            /** @example /status */
            text: string;
            enter?: boolean;
        };
        CommandOutput: {
            machine_id?: string | null;
            state: components["schemas"]["State"];
            live: boolean;
            /** Format: int32 */
            exit_code?: number | null;
            exit_reason?: string | null;
            /** Format: int64 */
            next: number;
            /** Format: int64 */
            head: number;
            /** Format: int64 */
            retained_start_offset: number;
            history_truncated: boolean;
            text: string;
            /** @description lossless bytes: `text` is a lossy UTF-8 lens, so pages with malformed bytes print from here. defaulted for old daemons; consumers fall back to `text` when empty. */
            bytes_b64?: string;
            /** @description verbatim pty output (no ONLCR translation): print as-is. absent (false) on old daemons, whose captures are cooked. */
            pty_raw_output?: boolean;
            /** @description a spawn-delivery worker has yet to record the startup outcome, so an exit seen now can still gain the reason and code of an undelivered prompt. old daemons omit it. */
            delivery_pending?: boolean;
            capture_incomplete?: boolean;
            stderr?: null | components["schemas"]["CommandStream"];
        };
        CommandStream: {
            /** Format: int64 */
            next: number;
            /** Format: int64 */
            head: number;
            /** Format: int64 */
            retained_start_offset: number;
            history_truncated: boolean;
            text: string;
            bytes_b64: string;
        };
        CommitDiffResponse: {
            sha: string;
            subject: string;
            repo_root: string;
            files: components["schemas"]["ChangeSetFile"][];
        };
        CommitLink: {
            sha: string;
            subject: string;
            /** Format: double */
            confidence: number;
            reasons: string[];
        };
        /**
         * @description exactness of an activity row (`plans/learning-checkpoints.md` rule #4): native-hook, session-log and plugin sources are `Exact`; the PTY parser is `BestEffort`; derived facts such as transcript inference are `High`.
         * @enum {string}
         */
        Confidence: "exact" | "high" | "best_effort";
        ConfigError: {
            path: string;
            pointer: string;
            message: string;
        };
        ConfigExplanation: {
            path: string;
            value: unknown;
            revision: string;
            origins: components["schemas"]["ConfigOrigin"][];
        };
        ConfigOrigin: {
            scope: components["schemas"]["OriginScope"];
            path: string;
            pointer: string;
            operation: components["schemas"]["OriginOperation"];
        };
        ConfigRuntimeStatus: {
            active_revision?: string | null;
            /** Format: int64 */
            loaded_at_ms?: number | null;
            candidate_errors: components["schemas"]["ConfigError"][];
            warnings?: components["schemas"]["ConfigError"][];
            explanation?: null | components["schemas"]["ConfigExplanation"];
        };
        /** @enum {string} */
        ConfigScope: "global" | "project";
        ContextResponse: {
            session: components["schemas"]["SessionView"];
            /**
             * Format: int64
             * @description raw event-log cursor the response started from.
             */
            since_seq: number;
            chunks: components["schemas"]["SummaryChunk"][];
            /**
             * Format: int64
             * @description raw event-log cursor reached by the returned condensed chunks.
             */
            next_seq: number;
            tail_text: string;
            live: boolean;
            consumer?: string | null;
            advanced: boolean;
            summary_disabled_reason?: string | null;
        };
        ContextStatus: {
            state: string;
            source: string;
            desired?: string | null;
            applied?: string | null;
            machine_id: string;
            selected_sets: string[];
            paths: string[];
            detail?: string | null;
        };
        ContinueBody: {
            text?: string | null;
        };
        ControlBody: {
            text: string;
            enter?: boolean;
            source_session?: string | null;
            client_message_id?: string | null;
            /** @description Allow injection while GUI terminal views are attached. */
            bypass_attached_human?: boolean;
            /** @description Mail delivery priority (ignored for command and answer). */
            priority?: components["schemas"]["SendPriority"];
            hold?: null | components["schemas"]["SendHold"];
            cloud_service_sender?: null | components["schemas"]["CloudServiceSender"];
        };
        ControlResponse: {
            ok: boolean;
            session_id: string;
            kind: string;
            text: string;
            enter: boolean;
        };
        ConversationItem: {
            /** Format: int64 */
            seq: number;
            /** Format: int64 */
            ts_ms: number;
            kind: string;
            turn_id?: string | null;
            source?: string | null;
            confidence?: string | null;
            detail_availability: components["schemas"]["ItemDetailAvailability"];
            payload: components["schemas"]["Value"];
        };
        /** @enum {string} */
        DetailAvailability: "available" | "partial" | "unavailable";
        /**
         * @description One dock entry: an app view or a configured profile's live session, drawn as
         *     `symbol` (an SF Symbol name on iOS). View ids belong to the app, so the
         *     engine passes them through and an app skips one it does not have.
         */
        DockItem: {
            view?: string | null;
            profile?: string | null;
            symbol?: string | null;
        };
        /** @enum {string} */
        EmbeddedEngine: "fx" | "grok" | "acp";
        EncryptionEnrollmentRecordV1: {
            /** Format: int32 */
            version: number;
            request_id: string;
            algorithm: components["schemas"]["EncryptionKeyAlgorithm"];
            public_key: string;
            /** Format: int64 */
            current_epoch?: number | null;
            state: components["schemas"]["EncryptionEnrollmentState"];
            pairing_challenge: string;
            identity_signature: string;
        };
        EncryptionEnrollmentRequestV1: {
            /** Format: int32 */
            version: number;
            algorithm: components["schemas"]["EncryptionKeyAlgorithm"];
            network_id: string;
            public_key: string;
            pairing_challenge: string;
            identity_signature: string;
        };
        /** @enum {string} */
        EncryptionEnrollmentState: "pending" | "active";
        /** @enum {string} */
        EncryptionKeyAlgorithm: "X25519";
        /** @enum {string} */
        EscalationKind: "manager_send";
        /** @enum {string} */
        ExplicitResourceKind: "machine" | "project" | "worktree" | "task" | "session" | "spawn_target";
        /** @enum {string} */
        FileChangeKind: "added" | "modified" | "deleted" | "unknown";
        FileDiffSummary: {
            path: string;
            /** Format: int64 */
            additions: number;
            /** Format: int64 */
            deletions: number;
        };
        FinalOutput: {
            session_id: string;
            turn_id?: string | null;
            kind: string;
            text: string;
            /** Format: int64 */
            ts_ms: number;
        };
        /**
         * @description "Send final messages to me": the last assistant message of each completed
         *     turn reaches the owner as an update.
         */
        FinalUpdatesSettings: {
            final_updates: boolean;
        };
        FinishRefusal: {
            /** Format: int64 */
            at_ms: number;
            reason: string;
        };
        /**
         * @description Fleet-wide open-wait check for the finish backstop: this machine's own
         *     jobs plus one live question to every online peer. A wait runs where its
         *     command runs, addressed at whatever session sleeps through it, so the
         *     session owner's local jobs dir is the wrong place to look — this is how
         *     an idle session waiting on slow work on another machine stays unmarked.
         *     Peers that cannot be reached are reported, not vetoed: an unreachable
         *     peer cannot report, and pinning every finish mark on a peer outage would
         *     trade one wrong mark for a fleet-wide wedged backstop. The answer also
         *     names the session's owner and whether its store was consulted, so CLI
         *     probes (`tm wait --open`, the reply watcher's idle check) can tell a
         *     proven none from an uncovered owner; the backstop keeps its documented
         *     unvetoed behavior and reads only `open`.
         */
        FleetWaitsOpenResponse: {
            open: boolean;
            checked: string[];
            unreachable: string[];
            owner?: string | null;
            owner_covered: boolean;
            /**
             * @description the open wait jobs behind `open`, each with the `machine` that runs it
             *     and its `machine_label`;
             *     free text is redacted as `tm wait --list` prints it.
             */
            jobs: Record<string, never>[];
        };
        /**
         * @description Detected framework. `unknown` is a real listening HTTP server we could
         *     not classify (still useful to surface); a non-HTTP listener yields no
         *     record at all.
         * @enum {string}
         */
        Framework: "vite" | "next" | "one" | "vxrn" | "expo" | "metro" | "unknown";
        GitCommitSummary: {
            sha: string;
            short_sha: string;
            subject: string;
            author: string;
            /** Format: int64 */
            authored_at_ms: number;
            /** Format: int64 */
            committed_at_ms?: number;
            /** Format: int64 */
            landed_at_ms?: number | null;
            sessions?: string[];
        };
        GitPacePoint: {
            /** Format: int64 */
            committed_at_ms: number;
            sessions?: string[];
        };
        /** @enum {string} */
        HandoffFidelity: "summary" | "full";
        HandoffPromptBody: {
            /** @description `summary` includes summary + tail; `full` also exports the complete denoised transcript. */
            fidelity?: components["schemas"]["HandoffFidelity"];
            /** @description Recent denoised PTY lines to inline. */
            lines?: number;
            /** @description Operator note appended to the prompt. */
            message?: string | null;
        };
        HandoffPromptResponse: {
            prompt: string;
            summary_headline?: string | null;
            /** @description Exported transcript path when `fidelity` is `full`. */
            transcript_path?: string | null;
            transcript_rows?: number | null;
            recovery_ref?: string | null;
        };
        /** @enum {string} */
        Harness: "claude" | "codex" | "opencode" | "pi" | "grok" | "agy" | "muse" | "fx" | "shell" | "other";
        /**
         * @description The stable Team Machine-owned contract for one harness. Provider/model
         *     configuration is intentionally absent: it belongs to a route overlay.
         */
        HarnessCapabilityDescriptor: {
            harness: string;
            /** Format: int32 */
            version: number;
            revision: string;
            launch_schema: string;
            streaming: components["schemas"]["CapabilityFact"];
            transport: components["schemas"]["CapabilityTransport"];
            permissions: components["schemas"]["CapabilityPermissions"];
            sandbox: components["schemas"]["CapabilitySandbox"];
            mcp: components["schemas"]["CapabilityFact"];
            attachments: components["schemas"]["CapabilityAttachments"];
            input: components["schemas"]["CapabilityInput"];
            history: components["schemas"]["CapabilityHistory"];
            transcript: components["schemas"]["CapabilityTranscript"];
            degraded: components["schemas"]["CapabilityDegraded"];
        };
        HeavyAdmissionCounts: {
            /** Format: int32 */
            live_agents: number;
            /** Format: int32 */
            held_jobs: number;
        };
        InboundDeliveryResponse: components["schemas"]["SendDelivery"] & {
            sessionId?: string | null;
            starting?: boolean;
            receipt?: string | null;
        };
        InboundRequest: {
            route: components["schemas"]["MessengerRoute"];
        };
        InboxAnswer: {
            id: string;
            /** @description exactly one of `text` or `optionIndex`. */
            text?: string | null;
            optionIndex?: number | null;
            answerData?: unknown;
        };
        InboxImageRef: {
            share_id: string;
            mime_type?: string | null;
        };
        InboxItem: {
            itemId: string;
            kind: components["schemas"]["InboxKind"];
            threadKey: string;
            threadTitle: string;
            sessionId?: string | null;
            machineId?: string | null;
            projectId?: string | null;
            title: string;
            body?: string;
            severity?: string | null;
            payload?: null | components["schemas"]["InboxPayload"];
            /** Format: int64 */
            createdAtMs: number;
            /** Format: int64 */
            readAtMs?: number | null;
            /** Format: int64 */
            answeredAtMs?: number | null;
            answer?: string | null;
            answerData?: unknown;
            withdrawn?: string | null;
            muted?: boolean;
            /** Format: int32 */
            repeatCount?: number;
            /** Format: int64 */
            lastRepeatMs?: number;
            /** @description what makes two items the same for repeat collapse; stored so a change to the digest inputs cannot split an existing thread's collapsed run. */
            digest?: string;
            /**
             * Format: int64
             * @description when something claimed this item to hand it to an agent. store-only: it exists so a rule fires once, since `after_repeats = 3` would otherwise re-send on every repeat past three. a claim, not a receipt: read it with `escalated_ok`.
             */
            escalatedAtMs?: number | null;
            escalatedKind?: null | components["schemas"]["EscalationKind"];
            /** @description whether the hand-off landed: `None` in flight, `Some(false)` failed. the claim survives a failure, since clearing it would let the reconcile loop and the alert handler both send on recovery, so "is somebody on the hook" must read this field too. */
            escalatedOk?: boolean | null;
        };
        /** @enum {string} */
        InboxKind: "share" | "update" | "question" | "alert";
        InboxPayload: {
            share_id?: string | null;
            share_kind?: null | components["schemas"]["ShareKind"];
            share_digest?: string | null;
            auto_open?: boolean | null;
            url?: string | null;
            path?: string | null;
            mime_type?: string | null;
            options?: components["schemas"]["InboxQuestionOption"][];
            images?: components["schemas"]["InboxImageRef"][];
            replace_key?: string | null;
            /** @description whether a caller is still parked on this question: only `--wait` posts `true`, a timed-out wait sets it `false`, absent means yes. it controls answer routing only; unanswered questions keep their priority and retention until an explicit answer settles them. */
            awaiting_answer?: boolean | null;
            secret_request?: null | components["schemas"]["SecretRequest"];
            secret_shown?: null | components["schemas"]["SecretShown"];
            approval_request?: null | components["schemas"]["ApprovalRequest"];
        };
        InboxQuestionOption: {
            label: string;
        };
        InboxThread: {
            threadKey: string;
            title: string;
            projectId?: string | null;
            machineId?: string | null;
            unread: number;
            blockingQuestions: number;
            muted: boolean;
            /** Format: int64 */
            lastActivityMs: number;
            latestTitle: string;
            latestKind: components["schemas"]["InboxKind"];
            items: components["schemas"]["InboxItem"][];
        };
        InputBody: {
            bytes_b64: string;
        };
        /** @enum {string} */
        ItemDetailAvailability: "available" | "partial";
        /**
         * @description Body of `POST /api/task-lane-sync`: the lane's cache directory and the
         *     task ids written since the last sync.
         */
        LaneSyncRequest: {
            dir: string;
            ids?: string[];
        };
        LaunchAccountMetadata: {
            provider: string;
            requested: string;
            strategy: components["schemas"]["AccountRoutingStrategy"];
            pool?: string[];
            name?: string | null;
            home?: string | null;
            service_tier?: string | null;
            fallback_reason?: string | null;
            status_at_start: components["schemas"]["AccountStatus"];
            project_id?: string | null;
        };
        LaunchLookupResp: {
            record?: null | components["schemas"]["Value"];
            session_id?: string | null;
            pending?: boolean;
            progress?: null | components["schemas"]["Value"];
            reserved?: boolean;
            found?: boolean | null;
            failed?: string | null;
            live?: boolean | null;
            exit_reason?: string | null;
            startup_failed?: boolean;
            settled_absent?: boolean;
        };
        /**
         * @description Immutable, redacted launch meaning. This is deliberately a separate type
         *     from the launch environment and command: neither secrets nor local paths
         *     can enter a receipt by construction.
         */
        LaunchReceipt: {
            launch_parent?: string | null;
            holder?: string | null;
            /** Format: int64 */
            compact_at?: number | null;
            /** Format: int32 */
            schema: number;
            route_id: string;
            machine_id: string;
            project_id?: string | null;
            catalog_revision: string;
            capability_revision: string;
            harness_descriptor_revision: string;
            provider_id: string;
            runner_id: string;
            harness: string;
            transport_kind: string;
            account_ref?: string | null;
            permission_set?: string | null;
            model_permission_floor?: string | null;
            model?: string | null;
            effort?: string | null;
            /**
             * @description whether structured caller effort replaced runner/agent defaults.
             *     absent on older receipts or raw effort argv, whose provenance is unknown.
             */
            effort_is_explicit?: boolean | null;
            reasoning?: string | null;
            compaction?: null | components["schemas"]["RunnerCompactionSetting"];
            mode: string;
            sandbox?: string | null;
            mcp_policy?: string | null;
            attachment_policy?: string | null;
            support_snapshot: {
                [key: string]: components["schemas"]["CapabilitySupport"];
            };
            descriptor_hash: string;
            /** Format: int64 */
            resolved_at_ms: number;
            usage?: null | components["schemas"]["ModelUsage"];
            /** Format: double */
            cost_usd?: number | null;
            budget?: null | components["schemas"]["SessionBudget"];
            /**
             * @description The runner group this launch was selected from, when a group chose its
             *     runner. A replacement for a refused session reselects from it.
             */
            runner_group?: string | null;
            /** @description Lane task associated with this lead launch, including on resume. */
            lane_task?: string | null;
            /** @description Task explicitly assigned by the launch. */
            task_id?: string | null;
            selection?: null | components["schemas"]["SelectionReport"];
            contributor_repo?: string | null;
        };
        /** @description Caller-selected launch options shared by spawn, federation, and replacement. */
        LaunchSpec: {
            /** @default [] */
            who: string[];
            /**
             * Format: int64
             * @default null
             */
            compact_at: number | null;
            /** @default null */
            agent: string | null;
            /** @default null */
            permissions: string | null;
            /** @default null */
            runner: string | null;
            /** @default null */
            group: string | null;
            /** @default {} */
            options: {
                [key: string]: components["schemas"]["OptionValue"];
            };
            /** @default null */
            effort_level: string | null;
            /** @default null */
            account: string | null;
            /** @default null */
            account_strategy: null | components["schemas"]["AccountRoutingStrategy"];
            /** @default [] */
            account_pool: string[];
            /** @default {} */
            selection: components["schemas"]["SelectionHints"];
            /** @default {} */
            artifact_overrides: components["schemas"]["ArtifactConfigOverrides"];
            /** @default null */
            prompt_override: string | null;
            /** @default null */
            tier_authority: string | null;
            /** @default null */
            slug: string | null;
            /** @default null */
            task: string | null;
            /** @default null */
            worktree: string | null;
            /** @default false */
            no_hydrate: boolean;
            /** @default null */
            execution_target: string | null;
            /** @default false */
            in_place: boolean;
        };
        Liveness: {
            source: components["schemas"]["LivenessSource"];
            state: components["schemas"]["LivenessState"];
            /** Format: int64 */
            observed_at_ms?: number | null;
            /** Format: int64 */
            age_ms?: number | null;
            /** Format: int64 */
            interval_ms?: number | null;
            projection_complete: boolean;
        };
        /** @enum {string} */
        LivenessSource: "local_socket" | "cloud_lease";
        /** @enum {string} */
        LivenessState: "live" | "dead" | "fresh" | "stale" | "expired";
        /** @description A discovered local dev server. */
        LocalServerRecord: {
            server_id: string;
            machine_id?: string | null;
            project_id?: string | null;
            /** Format: int32 */
            pid: number;
            cwd?: string | null;
            scheme: string;
            host: string;
            /** Format: int32 */
            port: number;
            framework: components["schemas"]["Framework"];
            name?: string | null;
            url: string;
            bundle_url?: string | null;
            hmr_url?: string | null;
            /** Format: int64 */
            last_seen_ms: number;
        };
        /**
         * @description The wire body of `POST /api/spawn` — and, by construction (see
         *     `cloud_spawn_body`), the *only* shape a cloud-routed spawn command ever
         *     carries. The sidecar's `assertSpawnPayload`/`localKeys` allow-list in
         *     `gui/server/src/cloud/machine-control.ts` must list exactly this
         *     struct's field names; a field added here without a matching key there
         *     makes every cloud spawn using it fail with "forbidden fields".
         */
        LocalSpawnBody: components["schemas"]["LaunchSpec"] & {
            early_receipt?: boolean;
            slot_fence?: null | components["schemas"]["SeriesFence"];
            cloud_origin?: string | null;
            cloud_privilege?: null | components["schemas"]["CloudSpawnPrivilege"];
            explicit_machine?: boolean;
            carried_files?: components["schemas"]["CarriedFile"][];
            /** @description working directory for the new local agent. */
            cwd: string;
            /** @description caller context used by the target's configured checkout mapper. */
            source_home?: string | null;
            project?: null | components["schemas"]["ProjectIdentity"];
            cwd_implicit?: boolean;
            /** @description an explicit exec directory stays literal instead of selecting a primary. */
            exec_explicit_cwd?: boolean;
            /** @description Harness invocation, e.g. `["claude"]` or `["codex"]`. */
            command?: string[];
            inline_mode?: null | components["schemas"]["RunnerMode"];
            inline_capture_provider_raw?: boolean | null;
            sidecars_off?: boolean;
            finish_notice_muted?: boolean;
            /**
             * @description Extra env from the caller. Merged over runner environment after the
             *     daemon resolves account and runner values.
             */
            env?: {
                [key: string]: string;
            };
            /** @description The caller's session id, recorded as the spawned worker's parent. */
            parent_id?: string | null;
            spawner_id?: string | null;
            adopt_session_id?: string | null;
            /**
             * @description Piped caller stdin for an explicit exec command, base64-encoded and
             *     capped at 1 MiB. Validated and staged on the launching machine.
             */
            stdin_b64?: string | null;
            /**
             * @description The pty captures output bytes verbatim (no ONLCR translation) for a
             *     waited inline command. Absent from older callers, which keep cooked
             *     captures.
             */
            pty_raw_output?: boolean;
            /** @description caller record for a task the target has not received through lane sync. */
            task_record?: string | null;
            /**
             * @description Caller-minted token naming this attempt. The daemon records the
             *     attempt under it before preparation (`crate::launch_attempt`) and
             *     stamps it on the session record, so a caller whose reply was lost
             *     reconciles instead of relaunching.
             */
            launch_token?: string | null;
        };
        LocalSpawnResp: {
            session_id?: string | null;
            launch_token?: string | null;
            preparing?: boolean;
            pending?: boolean;
            execution?: unknown;
        };
        MachineActionResp: {
            machine_id: string;
            payload: components["schemas"]["Value"];
        };
        MachineInfo: {
            machine_id: string;
            label: string;
            team_machine_version?: string | null;
            online: boolean;
            restarting: boolean;
            /** Format: int64 */
            last_seen_ms: number;
            load?: null | components["schemas"]["MachineLoad"];
            retention?: null | components["schemas"]["RetentionReport"];
            /** @description "self" for this daemon, "peer" for a federated machine. */
            role: string;
            placement?: null | components["schemas"]["MachinePlacement"];
            projection_state?: null | components["schemas"]["ProjectionState"];
            context_status?: null | components["schemas"]["ContextStatus"];
        };
        /**
         * @description `POST /api/machines/{id}/launch-lookup` — resolve a launch token on the
         *     machine that is preparing it. Read only unless `settle` is set, in which
         *     case a missing attempt is fenced as abandoned (spawn right required).
         */
        MachineLaunchLookupBody: {
            launch_token: string;
            /**
             * @description fence a missing attempt as abandoned so a late spawn refuses to
             *     begin. settling writes on the target, so it needs the spawn right
             *     there; without it the lookup stays read only.
             */
            settle?: boolean;
        };
        /** @description Machine load and reachability snapshot. */
        MachineLoad: {
            operating_system?: string | null;
            /** @description OS product version (e.g. `27.2.1` on macOS) for minimum-OS placement checks. */
            os_version?: string | null;
            /**
             * Format: double
             * @description 1-minute load average from `getloadavg(3)`.
             */
            load_1m: number;
            /**
             * Format: double
             * @description 5-minute load average from `getloadavg(3)`.
             */
            load_5m: number;
            /**
             * Format: double
             * @description 15-minute load average from `getloadavg(3)`.
             */
            load_15m: number;
            /**
             * Format: int64
             * @description Logical core count from the standard library's parallelism probe.
             */
            cores: number;
            /**
             * Format: int32
             * @description Internal battery charge percentage when macOS reports one.
             */
            battery_percent?: number | null;
            memory_pressure?: null | components["schemas"]["MemoryPressureLevel"];
            /**
             * Format: double
             * @description idle cpu share over the interval since the previous sample.
             */
            cpu_idle_percent?: number | null;
            /**
             * Format: double
             * @description idle cpu share across five minutes of kernel tick history.
             */
            cpu_idle_5m_percent?: number | null;
            /** Format: double */
            gpu_busy_percent?: number | null;
            /** Format: int64 */
            memory_available_bytes?: number | null;
            /**
             * Format: int64
             * @description free bytes on the configured job volume, or HOME when unconfigured.
             */
            disk_free_bytes?: number | null;
            /**
             * Format: int64
             * @description free bytes on HOME, where provider state, logs and simulator data live.
             */
            home_disk_free_bytes?: number | null;
            /** @description Console Aqua availability (`false` on macOS login window; omitted on Linux). */
            console_aqua?: boolean | null;
            /** @description Screen Recording approval for the installed tm-agent executable. */
            agent_screen_recording?: boolean | null;
            work_disk_is_home?: boolean | null;
            /**
             * Format: int64
             * @description total bytes of the job volume when it is a different filesystem from
             *     HOME; with `disk_free_bytes` it gives that volume's used share.
             */
            external_disk_total_bytes?: number | null;
            /** @description mounted local user storage, independent of job-volume admission policy. */
            storage_volumes?: components["schemas"]["StorageVolume"][] | null;
            /**
             * @description configured storage paths that do not answer a create within seconds. empty
             *     when all answer; an older binary omits it.
             */
            stalled_volumes?: components["schemas"]["StalledVolume"][];
            /**
             * Format: int32
             * @description Processes in uninterruptible wait (`U` on macOS, `D` on Linux) indicating stalled storage I/O.
             */
            io_stalled_processes?: number | null;
            /** Format: int32 */
            live_sessions?: number | null;
            /** Format: int32 */
            live_remote_sessions?: number | null;
            /** Format: int32 */
            simulator_claims?: number | null;
            /**
             * Format: int32
             * @description Active working sessions (excludes shells and hours-idle agents).
             */
            active_sessions?: number | null;
            /**
             * Format: int32
             * @description The part of `active_sessions` launched with an execution target, whose
             *     shell runs on another host. `None` is an older binary.
             */
            active_remote_sessions?: number | null;
            /** @description Active remote sessions on this machine, grouped by their shell host. */
            remote_sessions_by_host?: {
                [key: string]: number;
            } | null;
            /**
             * Format: int64
             * @description When this load snapshot was measured, independent of connection health.
             */
            sampled_at_ms?: number | null;
            /**
             * Format: int64
             * @description Cumulative count of heavy command refusals by the policy hook on this machine.
             */
            heavy_command_refusals?: number | null;
            windows?: null | components["schemas"]["WindowSummary"];
            routes?: null | components["schemas"]["RouteReport"];
        };
        /** @enum {string} */
        MachinePlacement: "pool" | "last_resort" | "explicit" | "excluded";
        MachineSpawnBody: components["schemas"]["LaunchSpec"] & {
            actor?: null | components["schemas"]["Actor"];
            early_receipt?: boolean;
            carried_files?: components["schemas"]["CarriedFile"][];
            /**
             * @description Working directory for the spawn. The target maps it onto its own
             *     checkout of the caller's project (see `project`), so this may be a
             *     caller path that exists nowhere on the target.
             */
            cwd?: string | null;
            project?: null | components["schemas"]["ProjectIdentity"];
            /** @description Home directory of the caller, for the home-relative fallback mapping. */
            source_home?: string | null;
            /**
             * @description The caller sent its own implicit cwd (no `--cwd`): fall back to the
             *     target home when the mapped path is missing and no project identity
             *     resolves. Absent from older callers, which keep strict validation.
             */
            cwd_implicit?: boolean;
            /**
             * @description The cwd came from `exec --cwd` and names a path on this machine: it
             *     is validated literally, with no home-relative or project mapping.
             *     Absent from older callers, which keep the previous mapping behavior.
             */
            exec_explicit_cwd?: boolean;
            /** @description Session whose worker tree owns this launch. */
            parent_id?: string | null;
            spawner_id?: string | null;
            /** @description Re-adopt an ended Team Machine session id for a native harness resume. */
            adopt_session_id?: string | null;
            /** @description Harness invocation (everything after `--`), e.g. `["claude"]`. */
            command: string[];
            inline_mode?: null | components["schemas"]["RunnerMode"];
            inline_capture_provider_raw?: boolean | null;
            sidecars_off?: boolean;
            finish_notice_muted?: boolean;
            env?: {
                [key: string]: string;
            };
            /**
             * @description Piped caller stdin for an explicit exec command, base64-encoded and
             *     capped at 1 MiB. Absent from older callers, which keep EOF behavior.
             */
            stdin_b64?: string | null;
            /**
             * @description The pty captures output bytes verbatim (no ONLCR translation) for a
             *     waited inline command. Absent from older callers, which keep cooked
             *     captures.
             */
            pty_raw_output?: boolean;
            /**
             * @description The spawner's copy of the task record, materialized on the target when
             *     its checkout has not fetched the task's ref yet.
             */
            task_record?: string | null;
            /**
             * @description Unique launch token minted by the caller to identify this spawn if the
             *     reply is lost.
             */
            launch_token?: string | null;
        };
        MachineSpawnResp: {
            session_id?: string | null;
            reply_lost?: boolean;
            pending?: boolean;
            preparing?: boolean;
            launch_token?: string | null;
            machine?: string | null;
            worktree?: string | null;
            resolve?: string | null;
        };
        MachineUpdateBinaryBody: {
            bytes_b64: string;
            sha256: string;
            git_sha: string;
            runtime_bytes_b64: string;
            runtime_sha256: string;
        };
        /** @enum {string} */
        MemoryPressureLevel: "normal" | "warning" | "critical";
        MessengerOverview: {
            configuredAccounts: components["schemas"]["PublicMessengerAccount"][];
            pendingSetups: components["schemas"]["TelegramSetup"][];
            runtime?: unknown;
        };
        MessengerPostRequest: {
            reuseParent?: boolean;
            route?: string | null;
            channel?: string | null;
            /** @description with `channel`, the parent message ts of a thread in that channel to reply in */
            thread?: string | null;
            text: string;
        };
        MessengerPostResponse: {
            reused?: boolean;
            ok: boolean;
            messageId?: string | null;
        };
        MessengerReactRequest: {
            route: string;
            emoji: string;
        };
        MessengerRoute: {
            accountId: string;
            clientMessageId: string;
            /** Format: int64 */
            createdAtMs?: number | null;
            /** Format: int64 */
            acceptedAtMs?: number | null;
            inboundText: string;
            messageId: string;
            outboundText?: string | null;
            /** Format: int64 */
            repliedAtMs?: number | null;
            sessionId?: string | null;
            sessionReference?: string | null;
            platform?: string | null;
            authorTeamId?: string | null;
            authorId?: string | null;
            channelId?: string | null;
            status?: string | null;
            threadId: string;
            turnId?: string | null;
        };
        ModelUsage: {
            /** Format: int64 */
            input_tokens: number;
            /** Format: int64 */
            cached_input_tokens: number;
            /** Format: int64 */
            output_tokens: number;
            /** Format: int64 */
            reasoning_output_tokens: number;
        };
        MoveToMachineBody: {
            machine_id: string;
            account?: string | null;
        };
        MoveToMachineResult: {
            preflight?: null | components["schemas"]["PreflightReport"];
        };
        NetworkInviteBody: {
            label: string;
            /**
             * Format: int64
             * @description TTL in seconds; defaults to 600 (10 min).
             */
            ttl_secs?: number;
        };
        NetworkInviteResp: {
            link?: string | null;
            token: string;
            /** Format: int64 */
            expires_at_ms: number;
            network_id: string;
        };
        NetworkKickBody: {
            machine_id: string;
        };
        NetworkKickResp: {
            revoked: boolean;
            was_connected: boolean;
        };
        NetworkRenameBody: {
            machine_id: string;
            label: string;
        };
        NetworkRenameResp: {
            renamed: boolean;
            was_connected: boolean;
        };
        OptionValue: string | boolean;
        OrganizeBody: {
            parent: string;
        };
        OrganizeResult: {
            session: string;
            parent: string;
            previous_parent?: string | null;
        };
        /** @enum {string} */
        OriginOperation: "define" | "replace" | "narrow" | "select";
        /** @enum {string} */
        OriginScope: "engine" | "global" | "project" | "agent" | "team" | "request";
        /**
         * @description The owner's one-line lane report: where this task stands, in the owner's
         *     own words, with the time the owner wrote it. Advisory only — it never
         *     moves [`TaskStatus`], claims, or any other field, so there is exactly one
         *     task status authority. Sweeps read it with `tm task list --json` instead
         *     of waking the owner.
         * @enum {string}
         */
        OwnerState: "blocked" | "needs" | "landed";
        /**
         * @description One coherent owner report: a state, one line of text, and the owner's
         *     write time (ms since epoch). Stored whole on the task and merged whole
         *     (last-writer-wins by its field mark), so concurrent edits to other fields
         *     never tear it apart.
         */
        OwnerStatus: {
            state: components["schemas"]["OwnerState"];
            /** @description Single line, at most [`OWNER_STATUS_MAX_LEN`] chars. */
            text: string;
            /**
             * Format: int64
             * @description `now_ms` when the owner wrote it — the time lane reports show.
             */
            updated_at: number;
        };
        PairRequestBody: {
            machine_id: string;
            label: string;
            session_prefix?: string;
            session_prefix_locked?: boolean;
            pubkey: string;
            encryption_enrollment: components["schemas"]["EncryptionEnrollmentRequestV1"];
        };
        PairResponseBody: {
            network_id: string;
            machine_token: string;
            trust_fingerprint: string;
            session_prefix: string;
            encryption_enrollment: components["schemas"]["EncryptionEnrollmentRecordV1"];
        };
        PauseState: {
            paused: boolean;
            /** Format: int32 */
            held_mail: number;
        };
        PendingQuestion: {
            prompt: string;
            options?: components["schemas"]["QuestionOption"][] | null;
            request_id?: string | null;
            approval?: boolean;
        };
        PermissionScope: components["schemas"]["RelationshipScope"] | {
            kind: components["schemas"]["ExplicitResourceKind"];
            resource: string;
        };
        PlanStep: {
            title: string;
            status: components["schemas"]["PlanStepStatus"];
        };
        /** @enum {string} */
        PlanStepStatus: "pending" | "active" | "done";
        PreflightReport: {
            cwd: string;
            harness_version: string;
            /** @description empty means the resumed prompt prefix is byte-identical. */
            cold_reasons?: string[];
        };
        /** @description daemon-attested privilege facts of spawning session; gated session env is never authority. */
        PrivilegeOrigin: {
            session: string;
            model?: string | null;
            effort?: string | null;
            runner?: string | null;
        };
        /** @description cross-machine project identity: the repo's root commit plus the caller cwd's path inside the repo. one definition shared by capacity placement (`src/placement.rs`, `src/serve.rs`) and the mobile machine picker (`gui/interface/tm/mobile/machinePicker.ts`); `docs/placement.md` states the rule. */
        ProjectIdentity: {
            root_commit: string;
            /** @description repo-relative path from the toplevel to the caller cwd. always `""` inside a linked worktree: that maps to the peer's primary checkout unless the peer holds the same path as a checkout of the project. */
            relpath: string;
            from_worktree: boolean;
        };
        ProjectRecord: {
            project_id: string;
            /**
             * Format: int32
             * @description durable daemon-assigned palette slot; clients render the replicated value and never derive a color from project order or path.
             */
            color_slot: number;
            machine_id?: string | null;
            name: string;
            cwd: string;
            git_root?: string | null;
            root_commit?: string | null;
            branch?: string | null;
            head?: string | null;
            scope: string;
        };
        /** @enum {string} */
        ProjectionState: "complete" | "stale" | "missing";
        ProviderCapabilityCatalog: {
            /** Format: int32 */
            schema: number;
            revision: string;
            harness_descriptors: components["schemas"]["HarnessCapabilityDescriptor"][];
            entries: components["schemas"]["ProviderCapabilityEntry"][];
        };
        ProviderCapabilityEntry: {
            /** @description A configured provider identity, not a Team Machine vendor enum. */
            provider_id: string;
            label: string;
            adapter: string;
            route_id: string;
            runner_ids: string[];
            harnesses: string[];
            descriptor_source: string;
            /** Format: int32 */
            descriptor_version: number;
            descriptor_revision: string;
            launch_schema: string;
            streaming: components["schemas"]["CapabilityFact"];
            available: boolean;
            availability_reason?: string | null;
            /**
             * Format: int64
             * @description Wall-clock observation of a real probe. Absent while `probe.state` is
             *     `not_run` so an unchanged config snapshot stays byte-identical.
             */
            observed_at_ms?: number | null;
            probe: components["schemas"]["CapabilityProbe"];
            transport: components["schemas"]["CapabilityTransport"];
            models?: null | components["schemas"]["CapabilityModels"];
            auth: components["schemas"]["CapabilityAuth"];
            permissions: components["schemas"]["CapabilityPermissions"];
            sandbox: components["schemas"]["CapabilitySandbox"];
            mcp: components["schemas"]["CapabilityFact"];
            attachments: components["schemas"]["CapabilityAttachments"];
            input: components["schemas"]["CapabilityInput"];
            history: components["schemas"]["CapabilityHistory"];
            transcript: components["schemas"]["CapabilityTranscript"];
            degraded: components["schemas"]["CapabilityDegraded"];
        };
        ProviderLimitWedge: {
            provider_event?: boolean;
            /** Format: int64 */
            detected_at_ms: number;
            reason: string;
            /** Format: int64 */
            reset_at_ms?: number | null;
        };
        ProviderThread: {
            native_session_id: string;
            synced_through_run: string;
            machine_id?: string | null;
        };
        PtyReapedMarker: {
            state: components["schemas"]["ReapedMarkerState"];
            /** Format: int64 */
            at_ms: number;
            reason: components["schemas"]["ReapReason"];
            /** Format: int64 */
            reclaimed_bytes: number;
            error?: string | null;
        };
        PublicGroupModel: {
            id: string;
            label: string;
        };
        PublicMessengerAccount: {
            id: string;
            platform: string;
            session: string;
            userName: string;
            allowedUserIds: string[];
            allowedChatIds: string[];
        };
        PublicRunner: {
            /** Format: int64 */
            compact_at?: number | null;
            id: string;
            source: components["schemas"]["PublicRunnerSource"];
            adapter: string;
            execution: components["schemas"]["RunnerExecution"];
            provider?: string | null;
            mode: components["schemas"]["RunnerMode"];
            capture_provider_raw: boolean;
            sidecars?: boolean | null;
            options: {
                [key: string]: components["schemas"]["RunnerOptionSchema"];
            };
            defaults: {
                [key: string]: components["schemas"]["OptionValue"];
            };
            /**
             * @description whether a person can launch this runner here. account pauses and quota
             *     limits never block a person: the session starts and the provider says.
             */
            available: boolean;
            unavailable_reason?: string | null;
            /**
             * @description why automatic agent launches skip this runner here when a person can
             *     still launch it: a paused, exhausted or otherwise unroutable account.
             */
            agent_refusal?: string | null;
            account_provider?: string | null;
            account_ids: string[];
            active_account?: string | null;
            default_account?: string | null;
            presentation: components["schemas"]["RunnerPresentation"];
            compaction?: null | components["schemas"]["RunnerCompactionSetting"];
        };
        PublicRunnerCatalog: {
            revision: string;
            runners: components["schemas"]["PublicRunner"][];
        };
        /**
         * @description A named set of runners selected by capability rather than by name
         *     (`xs`/`sm`/`md`/`lg`/`xl`/`xxl` and any custom ones).
         */
        PublicRunnerGroup: {
            id: string;
            runners: string[];
            /** @description Models selected by members of a group offered in the launch sheet. */
            models?: components["schemas"]["PublicGroupModel"][] | null;
        };
        /** @enum {string} */
        PublicRunnerSource: "global";
        QuestionOption: {
            label: string;
            description?: string | null;
        };
        /** @enum {string} */
        ReapReason: "age" | "budget";
        /** @enum {string} */
        ReapedMarkerState: "prepared" | "complete" | "error";
        /** @enum {string} */
        RelationshipScope: "self" | "parent" | "children" | "team" | "project" | "machine" | "network";
        RemoteGitSource: {
            name: string;
            /** Format: int64 */
            checked_at_ms: number;
        };
        ResolvedRunnerSchema: {
            presentation: components["schemas"]["RunnerPresentation"];
            options: {
                [key: string]: components["schemas"]["RunnerOptionSchema"];
            };
        };
        RespawnAbandonRequest: {
            request_id: string;
            reason: string;
        };
        RespawnAbandonResult: {
            predecessor: string;
            request_id: string;
            /** @description the derived successor token, now fenced so no wrapper can start under it. */
            launch_token: string;
            /** @description false when an earlier call already abandoned the request. */
            abandoned_now: boolean;
            /**
             * @description true when an executor still held the request: the cancellation is
             *     recorded and the executor refuses to start the successor.
             */
            queued?: boolean;
        };
        RespawnDaemonRequest: components["schemas"]["LaunchSpec"] & {
            resume_mode?: null | components["schemas"]["ResumeMode"];
            /** Format: int64 */
            reboot_boot_ms?: number | null;
            account_authority?: string | null;
            confirm_model_change?: boolean;
            /**
             * @description Continue the native conversation after a resume check or an explicit
             *     account switch.
             */
            confirm_resume?: boolean;
            /** @description one logical operation, preserved across transport retries */
            request_id?: string | null;
            resume?: boolean;
            /** @description handoff text is composed with the brief on the owning machine. */
            handoff?: string | null;
            /**
             * @description Require the owning daemon to support launch before retirement. Every
             *     fresh replacement settles custody and retires inside the executor.
             */
            keep_original?: boolean;
            /**
             * @description Start idle: stage the composed first prompt as pending context and
             *     inject nothing, so the replacement starts no turn until its first
             *     send. Fresh starts only; `--resume` already injects nothing.
             */
            idle?: boolean;
            /**
             * @description Relaunch away from a provider refusal: drop the recorded account so
             *     routing picks the next eligible one in the pool, and reselect from the
             *     recorded agent or runner group. Refuses unless the replacement lands on
             *     a usable runner and account other than the refused pair.
             */
            reroute?: boolean;
            /**
             * @description Workspace on the machine that runs the replacement. Native resume
             *     requires an existing managed worktree on the owning machine.
             */
            cwd?: string | null;
            /**
             * @description With `cwd`, stop a working session first and relocate it instead of
             *     refusing until it is idle. Owner-local like `cwd`: omitted from the
             *     cloud projection, so the sidecar's exact-keys check refuses it there
             *     and the CLI checks `respawn_cwd_stop_first` before launching anything.
             */
            stop_first?: boolean;
            /**
             * @description Launch a fresh successor on this machine and retire the predecessor
             *     after the successor is ready.
             */
            target_machine?: string | null;
        };
        RespawnResult: {
            resume_check?: null | components["schemas"]["ResumeCheck"];
            old_id?: string | null;
            new_id: string;
            resumed: boolean;
            /**
             * @description a fresh replacement carries its predecessor's launch brief: injected
             *     as its first prompt, or staged as pending context when idle
             */
            brief_resent?: boolean;
        };
        RespawnSettleRequest: {
            request_id: string;
        };
        /** @enum {string} */
        RestartPolicy: "off" | "same_group" | "same_model";
        RestartSettings: {
            restart_policy: components["schemas"]["RestartPolicy"];
        };
        ResumeCheck: {
            reason?: string | null;
            account?: string | null;
            accounts: string[];
        };
        /** @enum {string} */
        ResumeMode: "check" | "summary";
        RetentionPolicy: {
            /** Format: int64 */
            session_log_retention_days?: number;
            /** Format: int64 */
            retention_days: number;
            /** Format: int64 */
            disk_budget_mb: number;
            /** Format: int64 */
            unused_log_grace_ms?: number;
        };
        RetentionReport: {
            policy?: null | components["schemas"]["RetentionPolicy"];
            /**
             * @description False until a reviewed plan has been applied once. While false the
             *     background daemon only plans and reports; it never deletes.
             */
            armed: boolean;
            /** Format: int64 */
            scan_at_ms?: number | null;
            /** Format: int64 */
            total_bytes: number;
            /** Format: int64 */
            live_bytes: number;
            live_count: number;
            /** Format: int64 */
            ended_bytes: number;
            ended_count: number;
            /** Format: int64 */
            over_budget_bytes: number;
            planned_victim_count: number;
            /** Format: int64 */
            planned_reclaim_bytes: number;
            /** Format: int64 */
            oldest_retained_at_ms?: number | null;
            protected_live_count: number;
            protected_fresh_count: number;
            plan_id?: string | null;
            /** Format: int64 */
            last_sweep_at_ms?: number | null;
            /** Format: int64 */
            last_reclaimed_bytes: number;
            last_reclaimed_count: number;
            last_error?: string | null;
        };
        /**
         * @description Per-transport reachability a machine reports about itself. The coordinator
         *     carries it beside the load so every reader sees the same facts.
         */
        RouteReport: {
            tailnet: components["schemas"]["TailnetState"];
            /** @description private IPv4 addresses on this machine's LAN interfaces. */
            lan?: string[];
        };
        RunnerCompactionSetting: {
            /**
             * Format: int64
             * @description the model's maximum context capacity in tokens.
             */
            context_window: number;
            /**
             * Format: int64
             * @description the token window this runner compacts at. claude holds back a fixed
             *     buffer below it, while codex takes it as the exact limit.
             */
            compact_at: number;
        };
        RunnerExecution: {
            /** @enum {string} */
            kind: "process";
        } | {
            engine: components["schemas"]["EmbeddedEngine"];
            /** @enum {string} */
            kind: "embedded";
        };
        /** @enum {string} */
        RunnerMode: "control" | "terminal";
        RunnerOptionChoice: {
            value: components["schemas"]["OptionValue"];
            label: string;
            description?: string | null;
            /**
             * Format: int64
             * @description the most context this choice may hold before compacting; a `model`
             *     entry with a small effective window (haiku) caps every configured
             *     threshold, so a group or agent launch cannot outgrow it.
             */
            compact_at?: number | null;
            compatible_with?: {
                [key: string]: components["schemas"]["OptionValue"][];
            };
            /**
             * @description the provider may train on what this model sees, so it runs only in a
             *     repository the engine's `contributor_repos` clears.
             */
            contributor?: boolean;
            /** @description free labels a launch can filter on (`--avoid slow`). */
            tags?: string[];
            /**
             * Format: double
             * @description multiplies the model's share of its group's launches; 1 unless set.
             */
            prefer?: number | null;
            /** @description what the model is good at, in words a launch asks for (`--need video`). */
            good_for?: string[];
        };
        /** @enum {string} */
        RunnerOptionKind: "enum" | "string" | "boolean";
        RunnerOptionSchema: {
            type: components["schemas"]["RunnerOptionKind"];
            label: string;
            values?: components["schemas"]["RunnerOptionChoice"][];
        };
        RunnerPresentation: {
            provider?: string | null;
            label: string;
            description?: string | null;
            icon?: string | null;
            create_session?: boolean;
        };
        RuntimeRepoStatus: {
            source_cwd: string;
            repo_head?: string | null;
            main_head?: string | null;
            build_matches_main?: boolean | null;
            /** Format: int32 */
            build_behind_main_by?: number | null;
            warning?: string | null;
        };
        ScopeSummary: {
            scope: string;
            session_count: number;
        };
        SecretRequest: {
            name: string;
            public_key: string;
            url?: string | null;
        };
        /** @description `tm app secret --show`: the value stays on the posting machine under this item's id; the row carries only what the card draws before a reveal. */
        SecretShown: {
            name: string;
            url?: string | null;
            /** Format: int64 */
            expires_at_ms: number;
        };
        /**
         * @description One unit of a segmented summary chunk: a piece of markdown plus an
         *     optional pointer back to the source range it was drawn from.
         */
        Segment: {
            md: string;
            source?: null | components["schemas"]["SegmentSource"];
        };
        /**
         * @description Where a summary segment was drawn from — lets a client tap a
         *     summary sentence and expand it back to its source. Best-effort: a
         *     segment may carry no source (it still renders, just isn't
         *     tappable).
         */
        SegmentSource: {
            /** Format: int64 */
            from_line: number;
            /** Format: int64 */
            to_line: number;
            /** @enum {string} */
            kind: "transcript";
        } | {
            /** Format: int64 */
            from_seq: number;
            /** Format: int64 */
            to_seq: number;
            /** @enum {string} */
            kind: "activity";
        } | {
            /** Format: int64 */
            from_line?: number;
            /** Format: int64 */
            to_line?: number;
            /** @enum {string} */
            kind: "manual";
        };
        /**
         * @description What one launch asks of selection beyond its group: `--avoid`, `--need`,
         *     `--private` and `--contributor`.
         */
        SelectionHints: {
            /** @description drop models carrying any of these catalog tags. */
            avoid?: string[];
            /** @description keep only models whose `good_for` lists every one of these words. */
            need?: string[];
            /** @description the launch carries private content whatever its repo says. */
            private?: boolean;
            /** @description the owner clears an `on_request` repo for contributor models. */
            contributor?: boolean;
        };
        /** @description What a launch records and prints about how its runner was chosen. */
        SelectionReport: {
            group: string;
            runner: string;
            /** @description unavailable preferred runners and their reasons when the group was a fallback. */
            fallback_from?: [
                string,
                string
            ][];
            /** Format: double */
            odds_percent: number;
            repo: string;
            /**
             * @description what the launch asked of selection; a replacement reselects under the
             *     same hints.
             */
            hints?: components["schemas"]["SelectionHints"];
            /** @description one cell per provider among the eligible members. */
            pace: string[];
            /** @description every drawable member with its odds in percent. */
            odds: [
                string,
                number
            ][];
        };
        SendDelivery: {
            /** @enum {string} */
            status: "delivered";
        } | {
            task: string;
            /** @enum {string} */
            status: "task_note";
        } | {
            reason: string;
            /** @enum {string} */
            status: "inserted";
        } | {
            reason: string;
            /** @enum {string} */
            status: "pending_startup";
        } | {
            reason: string;
            /** @enum {string} */
            status: "pending_busy";
        } | {
            reason: string;
            /** @enum {string} */
            status: "rejected_self";
        } | {
            question: string;
            options?: string[];
            answer_hint: string;
            /** @enum {string} */
            status: "pending_question";
        } | {
            reason: string;
            /** @enum {string} */
            status: "queued_mid_turn";
        } | {
            reason: string;
            /** @enum {string} */
            status: "pending_human_attached";
        } | {
            reason: string;
            /** Format: int64 */
            reset_at_ms?: number | null;
            /** @enum {string} */
            status: "pending_provider_limit";
        } | {
            reason: string;
            /** @enum {string} */
            status: "paused";
        } | {
            reason: string;
            /** @enum {string} */
            status: "already_delivered";
        } | {
            reason: string;
            /** Format: int64 */
            deliver_at_ms?: number | null;
            window_size: number;
            /** @enum {string} */
            status: "throttled";
        } | {
            reason: string;
            /** @enum {string} */
            status: "pending_offline";
        } | {
            reason: string;
            /** @enum {string} */
            status: "offline";
        } | {
            /** @enum {string} */
            status: "ack_refused";
        };
        /** @description holds a person's send in the mailbox until `turn_end`, `next_wake`, or `deadline` */
        SendHold: {
            /** @enum {string} */
            until: "turn_end";
        } | {
            /** @enum {string} */
            until: "next_wake";
        } | {
            /** Format: int64 */
            at_ms: number;
            /** @enum {string} */
            until: "deadline";
        };
        /**
         * @description Whether a send skips the mailbox throttle and requests an interrupt.
         * @enum {string}
         */
        SendPriority: "regular" | "priority" | "urgent";
        SeriesFence: {
            rule: Record<string, never>;
            children: string[];
            required_slots?: number | null;
            lead_machine?: string | null;
            placement?: string;
        };
        /** @enum {string} */
        SessionActionKind: "stop" | "send" | "answer" | "command" | "spawn" | "resume" | "respawn" | "move" | "detach" | "wake" | "wake_refused" | "interrupt" | "pause" | "unpause" | "unattributed_end" | "finish";
        /** @enum {string} */
        SessionActivityStatus: "thinking" | "coding" | "searching" | "reading" | "building" | "testing" | "running" | "writing" | "waiting" | "idle" | "done";
        SessionBindingResponse: {
            id: string;
        };
        SessionBudget: {
            /** Format: int64 */
            session_tokens: number;
            on_limit: components["schemas"]["BudgetAction"];
        };
        SessionControls: {
            send: boolean;
            command: boolean;
            answer: boolean;
            answer_options: boolean;
            terminal: boolean;
            stop: boolean;
        };
        /** @description `file_count` is files uncommitted right now across the distinct checkouts the tree works in, never committed files or files outside a repo. built once per request so the mobile client does not fan out a Git-history scan per child. */
        SessionGitActivity: {
            root_session_id: string;
            file_count: number;
            sessions: components["schemas"]["SessionGitChanges"][];
            commits: components["schemas"]["SessionGitCommit"][];
        };
        /** @description one session's live uncommitted files in an agent tree: its checkout minus files already claimed by an ancestor sharing it, so the tree sums without double-counting. */
        SessionGitChanges: {
            session_id: string;
            parent_id?: string | null;
            depth: number;
            project_id?: string | null;
            files: components["schemas"]["ChangeSetFile"][];
        };
        SessionGitCommit: {
            sha: string;
            subject: string;
            /** Format: int64 */
            committed_at_ms: number;
            project_id?: string | null;
            links: components["schemas"]["SessionGitCommitLink"][];
        };
        SessionGitCommitLink: {
            session_id: string;
            /** Format: double */
            confidence: number;
            reasons: string[];
        };
        /** @enum {string} */
        SessionKind: "worker" | "summarizer";
        /** @enum {string} */
        SessionKindFilter: "worker" | "all";
        SessionLineage: {
            id: string;
            parent_id?: string | null;
            state: components["schemas"]["State"];
            live: boolean;
        };
        /**
         * @description One sidecar write for a session: a new title, a summary post, or both. A
         *     title replaces only the one derived from the first prompt.
         */
        SessionNotesWrite: {
            title?: string | null;
            summary?: null | components["schemas"]["SummaryPost"];
            /**
             * Format: int64
             * @description the last event the summary covers, the `through_seq` of the transcript
             *     read it came from. 0 keeps the previous cursor.
             */
            through_seq?: number;
        };
        SessionNotesWritten: {
            title?: string | null;
            chunk?: null | components["schemas"]["SummaryChunk"];
        };
        SessionRecord: {
            execution_target?: null | components["schemas"]["Binding"];
            tier_authority?: string | null;
            /** Format: int64 */
            compact_at?: number | null;
            /** Format: int64 */
            compact_at_override?: number | null;
            id: string;
            machine_id?: string | null;
            project_id?: string | null;
            worktree_id?: string | null;
            /** Format: int32 */
            wrapper_pid?: number | null;
            /** Format: int32 */
            pid: number;
            command: string[];
            cwd: string;
            scope?: string;
            harness?: components["schemas"]["Harness"];
            kind?: components["schemas"]["SessionKind"];
            /** @description true when `tm _session` owns the PTY with no controlling terminal; only these are reaped after sitting idle, while interactive terminal sessions stay visible until closed. */
            headless?: boolean;
            /**
             * Format: int32
             * @description control protocol of this long-lived wrapper. `None` means the record predates stamping; not inferred as v1 because unstamped live wrappers can show either rollout behavior.
             */
            wrapper_protocol_version?: number | null;
            build_sha_short?: string | null;
            build_dirty?: boolean;
            agent?: string | null;
            permissions?: string | null;
            permission_override?: string | null;
            authorization_token_hash?: string | null;
            runner?: string | null;
            runner_mode?: null | components["schemas"]["RunnerMode"];
            runner_options?: {
                [key: string]: components["schemas"]["OptionValue"];
            };
            runner_schema?: null | components["schemas"]["ResolvedRunnerSchema"];
            agent_commands?: components["schemas"]["AgentCommand"][];
            config_revision?: string | null;
            launch_receipt?: null | components["schemas"]["LaunchReceipt"];
            config_context?: string | null;
            lifecycle_managed?: boolean;
            /** @description a fleet utility session (a `tm exec` remote shell, a deploy canary): its row publishes so exec routing reaches it, but it gets no `session_roster` row (`specs/mobile-overview-rows.md`). `None` means unknown: a cloud row its owner published before the column existed. */
            roster_hidden?: boolean | null;
            team_run_id?: string | null;
            parent_id?: string | null;
            spawner_id?: string | null;
            /** @description true once this session launched a worker on any machine: a lead whose workers all run elsewhere leaves no local child record, so the descendant census reads the fleet when this is set. monotonic, never cleared. */
            has_launched_worker?: boolean;
            workflow?: null | components["schemas"]["SessionWorkflow"];
            sidecars_off?: boolean;
            /**
             * Format: int64
             * @description coalescing window for inbound agent messages, in ms; `None` delivers each as it arrives. a session many agents report to pays one model turn per message, so the daemon stamps each agent send with the close of the current window and the idle nudge submits the whole window as one prompt. human and service messages ignore it ([`crate::delivery::SendOrigin`]). every planned launch defaults to fifteen minutes; `tm session inbox throttle` sets it.
             */
            throttle_interval_ms?: number | null;
            chat_controls?: components["schemas"]["ChatControls"];
            state?: components["schemas"]["State"];
            /**
             * Format: int64
             * @description first time this session reached an idle composer that can accept injected input. the control socket is live earlier, while a booting TUI can still discard PTY writes. once set, later running turns stay input-ready.
             */
            input_ready_at_ms?: number | null;
            awaiting_answer?: boolean;
            pending_question?: null | components["schemas"]["PendingQuestion"];
            provider_limit_wedge?: null | components["schemas"]["ProviderLimitWedge"];
            /**
             * Format: int64
             * @description when the current unanswered question started, from the event log: a stale value is "stuck", a fresh one a live back-and-forth. only set while `awaiting_answer`.
             */
            awaiting_since_ms?: number | null;
            latest_summary?: null | components["schemas"]["SummaryPreview"];
            activity_status?: null | components["schemas"]["SessionActivityStatus"];
            last_action?: string | null;
            /** Format: int64 */
            last_action_ts_ms?: number | null;
            /**
             * Format: int64
             * @description latest completed assistant prose row. unlike `last_action_ts_ms`, tool calls and file edits never advance it, so clients can use it as an honest unread cursor.
             */
            last_agent_message_ts_ms?: number | null;
            title?: string | null;
            /** @description compact slug for dense rows and human refs, fixed for the session's life by the first substantive prompt. rolling summaries never own it; the canonical id is still `id`. */
            slug?: string | null;
            slug_pinned?: boolean;
            harness_session_id?: string | null;
            claude_session_uuids?: string[];
            model?: string | null;
            effort?: string | null;
            privilege_origin?: null | components["schemas"]["PrivilegeOrigin"];
            launch_actor_kind?: null | components["schemas"]["ActorKind"];
            /** Format: int64 */
            started_at_ms: number;
            /** Format: int64 */
            last_state_change_ms?: number;
            socket_path?: string;
            pty_log_path?: string;
            /**
             * Format: int64
             * @description logical PTY offset where this attempt's output begins. a relaunch reusing a session id appends to the same pty log, so startup-failure classification must not read earlier bytes: a previous attempt's `Not logged in` tail would stop the fresh session.
             */
            pty_attempt_start_offset?: number;
            /** Format: int64 */
            pty_retained_start_offset?: number;
            pty_history_truncated?: boolean;
            pty_history_reaped?: null | components["schemas"]["PtyReapedMarker"];
            pause?: null | components["schemas"]["PauseState"];
            /** @description the pty captured output verbatim (post-processing off), so waited readers print it as-is. older records read as cooked captures, which undo ONLCR on the way out. */
            pty_raw_output?: boolean;
            command_streams?: boolean;
            /** Format: int64 */
            command_exit_observed_at_ms?: number | null;
            events_path?: string;
            summary_path?: string;
            /** Format: int64 */
            exited_at_ms?: number | null;
            /** Format: int64 */
            terminal_detached_at_ms?: number | null;
            /** Format: int32 */
            exit_code?: number | null;
            /** @description why a worker died fast or without doing work (a codex startup gate, or a generic early exit), classified from the pty-log tail at exit (`classify_silent_exit` in `pty.rs`) so a silent exit-0 names its cause. `None` for a normal exit. */
            exit_reason?: string | null;
            /** @description the authoritative startup outcome: true only when the session never got going. `exit_reason` also carries ordinary post-start notes (daemon restart, closed window), so receipts read this flag, never the reason text. */
            startup_failed?: boolean;
            claude_config_dir?: string | null;
            /** @description provider/endpoint env captured from the worker's launch environment beyond the OAuth account: a custom `ANTHROPIC_BASE_URL`, token and model aliases. empty for a plain Claude-account worker; captured live so renamed harnesses never go stale. worker sessions only. */
            provider_env?: {
                [key: string]: string;
            };
            launch_account?: null | components["schemas"]["LaunchAccountMetadata"];
            /**
             * Format: int64
             * @description when `tm finish` (or the finish backstop) marked the session done. the daemon closes it after `finish_grace_ms` unless a human attaches or a message lands first, either of which clears this. `None` means never finished, or resumed after a finish.
             */
            finished_at_ms?: number | null;
            /** Format: int64 */
            finish_grace_ms?: number | null;
            finish_backstop?: boolean;
            /**
             * Format: int64
             * @description the once-guard: a finish notifies the parent exactly once even if the daemon re-scans every sweep. cleared with `finished_at_ms`.
             */
            finish_notified_at_ms?: number | null;
            finish_notice_muted?: boolean;
            finish_result?: string | null;
            finish_refusal?: null | components["schemas"]["FinishRefusal"];
            /** @description unique launch token minted by the spawn requester: a federated spawn whose reply is lost is resolved by looking the token up on the target, so a transport failure never tempts a duplicate. */
            launch_token?: string | null;
            /** @description exact id of the run this one handed off to, written once by the respawn receipt executor after custody settles. operational addressing follows the chain to the newest incarnation, while logs, attribution, cleanup and custody read this exact record; a finished or stopped successor never makes this run current again. */
            successor_id?: string | null;
            successor_request_id?: string | null;
            /** Format: int64 */
            successor_committed_at_ms?: number | null;
            provider_threads?: {
                [key: string]: components["schemas"]["ProviderThread"];
            };
        };
        SessionSettings: components["schemas"]["RestartSettings"] | components["schemas"]["FinalUpdatesSettings"] | components["schemas"]["SessionSettingsRequest"] | components["schemas"]["AttentionSettings"];
        SessionSettingsRequest: {
            runner: string;
            options?: {
                [key: string]: components["schemas"]["OptionValue"];
            };
            /** @description stop the running turn, change the settings, then have the agent continue. */
            interrupt?: boolean;
        };
        SessionSettingsResponse: {
            runner: string;
            options: {
                [key: string]: components["schemas"]["OptionValue"];
            };
            model?: string | null;
            effort?: string | null;
            applies: components["schemas"]["SettingsTiming"];
        };
        SessionView: components["schemas"]["SessionRecord"] & {
            live: boolean;
            local: boolean;
            controls: components["schemas"]["SessionControls"];
            last_state_event?: null | components["schemas"]["Value"];
            liveness?: null | components["schemas"]["Liveness"];
            termination?: null | components["schemas"]["TerminationAttribution"];
            last_interrupt?: null | components["schemas"]["TerminationAttribution"];
            lifecycle_cause?: string | null;
            lifecycle?: null | components["schemas"]["Value"];
            /** @description rendered only by the owner's single-session view, so `tm task inbox --session` can read it for a session on another host. */
            inbox_task?: string | null;
            paused?: boolean | null;
        };
        /** @description presentation-only ownership for short-lived workers created by a workflow. separate from [`SessionRecord::parent_id`]: parentage controls lifecycle cascades and routing, this only tells roster UIs which run contains the worker. */
        SessionWorkflow: {
            run_id: string;
            workflow_id: string;
            title: string;
            owner_session_id?: string | null;
        };
        SessionsResponse: components["schemas"]["SessionView"][] | components["schemas"]["SessionLineage"][];
        SettingsResult: components["schemas"]["RestartSettings"] | components["schemas"]["FinalUpdatesSettings"] | components["schemas"]["SessionSettingsResponse"] | components["schemas"]["AttentionSettings"];
        /**
         * @description when a live settings change takes hold: codex moves the running turn, the other harnesses finish it first.
         * @enum {string}
         */
        SettingsTiming: "now" | "next_turn";
        ShareImageDimensions: {
            /** Format: int32 */
            width: number;
            /** Format: int32 */
            height: number;
        };
        /** @description One share item shown in the Share grid (`/api/share` canonical shape). */
        ShareItem: {
            /**
             * @description Row identity. Explicit shares include a per-event suffix so sharing the
             *     same target twice remains two events; implicit workspace rows stay path-stable.
             */
            shareId: string;
            kind: components["schemas"]["ShareKind"];
            /** @description The label shown in the grid. */
            title: string;
            /** @description Subtitle / secondary info (file size, session, route). */
            subtitle?: string | null;
            /** @description For File/Folder: the relative path within the workspace. */
            path?: string | null;
            /** @description For Url: the full URL (same as sites' `url`). */
            url?: string | null;
            /** @description For File: detected MIME type for preview routing. */
            mimeType?: string | null;
            imageDimensions?: null | components["schemas"]["ShareImageDimensions"];
            /** @description The workspace/project this belongs to. */
            projectId?: string | null;
            /** @description The session that owns this (for Url / Session items). */
            sessionId?: string | null;
            /**
             * @description The machine holding the bytes. A share outlives its session, so this is
             *     what a read routes at.
             */
            machineId?: string | null;
            /**
             * Format: int64
             * @description Timestamp for recency sort.
             */
            createdAtMs: number;
            /** @description Explicit agent-created shares auto-open as mobile PiP when first seen. */
            autoOpen?: boolean;
        };
        /**
         * @description What kind of share item this is — drives the icon + viewer in the GUI.
         * @enum {string}
         */
        ShareKind: "Url" | "File" | "Folder" | "Session";
        ShareUrlBody: {
            /** @description Session on this daemon to which the share belongs. */
            session: string;
            /** @description HTTP or HTTPS URL that readers can already reach. */
            url: string;
            title?: string | null;
            message?: string | null;
        };
        ShownSecretResponse: {
            value: string;
        };
        SiteRecord: {
            site_id: string;
            /**
             * @description the session that exposed it. local owners require a live socket;
             *     owners absent from this machine retain the explicit-share window.
             */
            session_id: string;
            scope: string;
            machine_id?: string | null;
            project_id?: string | null;
            /** @description defaults to the detected framework + port, e.g. "Vite · :3000". */
            title: string;
            scheme: string;
            host: string;
            /** Format: int32 */
            port: number;
            url: string;
            framework?: null | components["schemas"]["Framework"];
            /** Format: int64 */
            exposed_at_ms: number;
        };
        SlugBody: {
            name: string;
        };
        SourceResponse: {
            /** Format: int64 */
            chunk: number;
            /** Format: int64 */
            from_line: number;
            /** Format: int64 */
            to_line: number;
            /** Format: int64 */
            retained_start_offset: number;
            history_truncated: boolean;
            lines: string[];
            /** @enum {string} */
            kind: "transcript";
        } | {
            /** Format: int64 */
            from_seq: number;
            /** Format: int64 */
            to_seq: number;
            events: components["schemas"]["Value"][];
            /** @enum {string} */
            kind: "activity";
        };
        /**
         * @description Authenticated read model for `GET /api/spawn/inventory`. Identity and
         *     coverage ride along so partial or unsupported coverage stays explicit.
         */
        SpawnInventoryResponse: {
            coverage: string;
            machine_id: string;
            /** Format: int64 */
            daemon_started_at_ms: number;
            /** Format: int64 */
            tracking_since_ms: number;
            spawns: components["schemas"]["SpawnSnapshot"][];
        };
        /**
         * @description Where one accepted operation currently sits.
         * @enum {string}
         */
        SpawnPhase: "accepted" | "preparing" | "launching";
        /**
         * @description Minimal pre-session snapshot. Fingerprints and digests only: never a full
         *     command, env, bearer, or key.
         */
        SpawnSnapshot: {
            attempt_id: string;
            phase: components["schemas"]["SpawnPhase"];
            /** @description the slow step preparation is in now, when it has named one. */
            detail?: string | null;
            /** Format: int64 */
            started_at_ms: number;
            has_launch_token: boolean;
            launch_token_digest?: string | null;
            command_fingerprint: string;
        };
        SpeechConfig: {
            stt_engine?: string;
            parakeet_api_url?: string;
            whisper_model_size?: string;
            transcription_model?: string | null;
            /** @description HTTP(S) directory for uncached whisper.cpp model files. */
            whisper_model_base_url?: string | null;
            language?: string | null;
            custom_dictionary?: string[];
        };
        /**
         * @description A configured storage path whose opens block while `stat` still answers,
         *     as when an unanswered removable-volume consent request holds the queue.
         */
        StalledVolume: {
            path: string;
            /**
             * Format: int64
             * @description when the probe that has not returned began; the stall is at least this old.
             */
            first_seen_ms: number;
        };
        /** @enum {string} */
        State: "running" | "thinking" | "tool_call" | "idle" | "limit_wedged" | "errored" | "exited";
        StatusCache: {
            /** Format: int64 */
            cached_at_ms: number;
            /** Format: int32 */
            ahead?: number | null;
            /** Format: int32 */
            behind?: number | null;
            pr?: string | null;
            ci?: string | null;
        };
        /**
         * @description One mounted local filesystem. Capacities may be shared by APFS volumes;
         *     callers must never sum these rows to calculate machine capacity.
         */
        StorageVolume: {
            mount_path: string;
            /**
             * @description kernel filesystem identity plus device, stable for this mounted filesystem.
             *     this is not a persistent hardware UUID across reboot or remount.
             */
            filesystem_id: string;
            /** Format: int64 */
            total_bytes: number;
            /**
             * Format: int64
             * @description bytes available to the current user, matching the admission scalar.
             */
            free_bytes: number;
        };
        SummaryChunk: {
            /** Format: int64 */
            seq: number;
            /** Format: int64 */
            ts_ms: number;
            /**
             * Format: int64
             * @description PTY transcript offset the worker had reached when this chunk was
             *     produced. Lets a consumer correlate a chunk to bytes of source.
             */
            since_pty_offset: number;
            /** Format: int64 */
            until_pty_offset: number;
            /**
             * Format: int64
             * @description raw event-log range this condensed chunk advances over. `event_seq`
             *     is the 1-based `events.jsonl` row index used by WS replay and
             *     `/source?kind=activity`. when `since_event_seq > until_event_seq`,
             *     the chunk advances over no new raw rows and keeps the cursor at
             *     `until_event_seq`.
             */
            since_event_seq?: number;
            /** Format: int64 */
            until_event_seq?: number;
            /**
             * @description High-fidelity markdown body — the main payload a downstream
             *     consumer (review agent, UI) should read. Empty for legacy chunks
             *     produced before this field existed; renderer falls back to the
             *     bullet fields in that case.
             */
            body?: string;
            /**
             * @description Ordered segments of this summary, each optionally linked back to
             *     the source range it was drawn from. `body` is
             *     the flat join of these. Empty for chunks produced before this
             *     field existed — clients fall back to `body`.
             */
            segments?: components["schemas"]["Segment"][];
            /**
             * @description How this chunk was produced. `passthrough` means the cleaned PTY
             *     text was written directly (cheap, deterministic, no LLM call);
             *     `model` means a summarizer model compressed it.
             */
            source?: string;
            /**
             * @description Legacy bullet fields. Still parsed for back-compat with older
             *     chunks; new chunks should populate `body` instead.
             */
            current_state?: string[];
            new_activity?: string[];
            /**
             * @description One-line headline, derived. Useful for listing UIs. STABLE across
             *     chunks — it's the durable session-work title used for the session
             *     tab/list, not "what's new in this post".
             */
            headline?: string;
            /**
             * @description Compact generated slug for dense overview/list rows. New model chunks
             *     carry this explicitly; legacy chunks derive it from `headline` at preview
             *     time.
             */
            slug?: string;
            /**
             * @description One-line "what's NEW in THIS post" — distinct from the durable
             *     `headline`. A feed showing one post per chunk reads as N distinct
             *     titles instead of N copies of the stable session title. Empty for
             *     legacy chunks; renderers fall back to `headline`.
             */
            delta_title?: string;
            /**
             * Format: int32
             * @description How many near-identical monitor-loop posts this chunk has absorbed
             *     (heartbeat coalescing). `0` means a normal single post; `>0` means
             *     this chunk's `ts_ms`/offsets were bumped in place this many times
             *     instead of appending a fresh near-duplicate.
             */
            repeat_count?: number;
            /** @description Optional free-form notes from the model (e.g. blocked-on, questions). */
            notes?: string | null;
            /**
             * @description Ready-to-tap quick replies the summarizer proposes when the worker's
             *     latest output invites a short user response (a question, a decision, a
             *     confirmation). Phrased as the USER replying to the worker. 2-6 short
             *     options; empty when no response is warranted. NEVER rendered into the
             *     summary body/markdown, this is UI-only, so `tm show summary` and any
             *     agent reading the rolling summary never see it.
             */
            suggested_replies?: string[];
            /**
             * @description Semantic session posture the summarizer judged for this turn — one of
             *     the `status::*` canonical values. Drives the overview "needs you" signal.
             *     Empty for passthrough/legacy chunks (posture unknown). See `status`.
             */
            status?: string;
            /**
             * Format: float
             * @description The summarizer's confidence in `status`, 0.0..=1.0. 0 when unknown.
             */
            status_confidence?: number;
            /**
             * @description Durable, searchable topic tags for this session — canonical `tags::*`
             *     values, up to 3, the axis a human filters on. Empty for
             *     passthrough/legacy chunks; carried forward at preview time.
             */
            tags?: string[];
            /**
             * @description When `status` is `watching`/`blocked`, what the session is waiting on
             *     (a canonical `waiting::*` value, else ""). Qualifies the posture for
             *     scanning; momentary, so it travels with `status`, never alone.
             */
            waiting_on?: string;
        };
        SummaryPost: {
            headline: string;
            body?: string;
            /** @description folded onto the canonical topic tags that search filters on. */
            topics?: string[];
        };
        SummaryPreview: {
            /** Format: int64 */
            seq: number;
            /** Format: int64 */
            ts_ms: number;
            headline: string;
            /** @description Compact generated slug for dense overview/list rows. */
            slug?: string;
            /**
             * @description "What's NEW in this latest post" — distinct from the durable, title-like
             *     `headline` (which a remote board would otherwise just echo as the title).
             *     Empty for legacy chunks that predate the field.
             */
            delta_title?: string;
            /**
             * @description A bounded preview of the latest summary's CONTENT (the rolling-summary
             *     body), so a remote board/overview can show what each session is actually
             *     doing — not only its title. Capped so a many-session list stays small.
             */
            body?: string;
            /**
             * @description Ready-to-tap quick replies from the latest chunk (see
             *     `SummaryChunk::suggested_replies`). Drives the mobile composer's
             *     quick-reply chip bar; empty when the latest post invites no response.
             */
            suggested_replies?: string[];
            /**
             * @description Semantic session posture the summarizer judged for the latest turn (one
             *     of `status::*`, or "" when unknown). Drives the overview attention signal.
             */
            status?: string;
            /**
             * Format: float
             * @description Confidence in `status`, 0.0..=1.0. 0 when unknown.
             */
            status_confidence?: number;
            /**
             * @description Durable topic tags for this session (canonical `tags::*`, up to 3),
             *     carried forward from the most recent chunk that set them. Drives CLI
             *     `list --tag` search.
             */
            tags?: string[];
            /**
             * @description What the session is waiting on when `status` is `watching`/`blocked`
             *     (canonical `waiting::*`, else ""). Carried together with `status`.
             */
            waiting_on?: string;
        };
        TailProvenance: {
            /** Format: int64 */
            start: number;
            /** Format: int64 */
            end: number;
            byte_limited: boolean;
        };
        /**
         * @description State of this machine's Tailscale node, from its own daemon.
         * @enum {string}
         */
        TailnetState: "up" | "stopped" | "needs_login" | "absent" | "unknown";
        /** @description Apply one ordinary update across multiple tasks under one deadline and batch publish. */
        TaskBatchUpdateBody: components["schemas"]["TaskUpdateBody"] & {
            /** @description Task ids or unambiguous prefixes, resolved from the caller's `cwd`. */
            ids: string[];
        };
        TaskCreateBody: {
            /** @description Caller-chosen task id used to reconcile an interrupted create. */
            request_id?: string | null;
            /** @description Source of a non-agent CLI create, such as a scheduled command. */
            creator_origin?: string | null;
            /** @description Use the configured global task lane instead of the caller's project. */
            global?: boolean;
            title: string;
            body?: string | null;
            status?: string | null;
            assignees?: string[];
            labels?: string[];
            /** Format: int32 */
            priority?: number | null;
            placement?: string | null;
            parent_id?: string | null;
            blocked_by?: string[];
            /**
             * Format: double
             * @description Position in the assignees' queue; lower runs first.
             */
            queue_order?: number | null;
            /**
             * @description Working directory of the owning project. The task lands in that
             *     project's hidden Git-ref lane. Omitted → the global lane.
             */
            cwd?: string | null;
            /** @description URL-safe base64 of the caller's Unix working-directory bytes. */
            cwd_bytes?: string | null;
            /**
             * @description Owning project id (alternative to `cwd`; resolved from the daemon's
             *     project inventory).
             */
            project?: string | null;
            /** @description Opt into a publication receipt (`{task, publication}`) instead of a bare record. */
            receipt?: boolean;
        };
        /**
         * @description Evidence attached to a completion — a done-claim that carries proof. Lives
         *     ON the task (never a sidecar file), so it can't drift from the task it
         *     belongs to (the ClawTeam bug the design calls out).
         */
        TaskEvidence: {
            summary?: string | null;
            /** @description Test / validation commands that were run. */
            commands?: string[];
            /** @description Artifact / diff / screenshot paths. */
            artifacts?: string[];
        };
        TaskGetResponse: {
            /**
             * @description The task's JSON representation includes its markdown body; its status
             *     accounts for open blockers.
             */
            task: components["schemas"]["TaskRecord"];
            directory: string;
            freshness?: string | null;
            /** @description Every task this one names as a blocker, in its own order. */
            blockers: components["schemas"]["BlockerRow"][];
            /** @description Tasks in any lane that name this one as a blocker. */
            blocks: components["schemas"]["TaskRecord"][];
            /** @description With `notes`: every note, oldest first. */
            notes?: components["schemas"]["TaskNote"][] | null;
            /** @description With `notes`: notes the log names but could not supply. */
            missing_notes?: Record<string, never> | null;
        };
        /**
         * @description The id-map row for an external backend (Phase 2). Modeled now so the file
         *     format is stable; unused until GitHub/Linear adapters land.
         */
        TaskLink: {
            backend: string;
            remote_id: string;
            remote_url?: string | null;
        };
        TaskLinkBody: {
            /** @description Session id to attach as provenance. */
            session?: string | null;
            /** @description Full commit sha to attach as provenance; abbreviations are rejected. */
            commit?: string | null;
            /** @description Working directory; selects CLI link semantics when present. */
            cwd?: string | null;
            /** @description URL-safe base64 of the caller's Unix working-directory bytes. */
            cwd_bytes?: string | null;
            /** @description Resolved session ids to attach (requires `cwd`). */
            sessions?: string[];
            /** @description Full commit shas to attach, applied before sessions (requires `cwd`). */
            commits?: string[];
            /** @description Hexadecimal commit shas to remove and tombstone, applied last (requires `cwd`). */
            unlink_commits?: string[];
            /** @description Opt into a publication receipt (`{task, publication}`) instead of a bare record. */
            receipt?: boolean;
        };
        /** @description One note as a reader sees it: when it was written and its text. */
        TaskNote: {
            /**
             * Format: int64
             * @description Unix milliseconds, from the note id.
             */
            at: number;
            text: string;
        };
        TaskPublishBody: {
            /** @description Caller working directory; its project lane selects the task, then the global lane. */
            cwd?: string | null;
            /** @description URL-safe base64 of the caller's Unix working-directory bytes. */
            cwd_bytes?: string | null;
        };
        TaskPublishResponse: {
            /** @description Full resolved task id. */
            id: string;
            /** @description Remote the origin acknowledged the task refs on. */
            remote: string;
            published: boolean;
        };
        /**
         * @description The canonical Task. A small fixed core plus an open `extra` bag. The `body`
         *     field is the markdown *after* the frontmatter fence — it is serialized as
         *     the file body, never inside the YAML (`#[serde(skip)]`).
         */
        TaskRecord: {
            /** @description Stable opaque local id (`t-<base36ms>-<pid><seq>`). */
            id: string;
            /** @description One-line imperative title ("Fix send tap regression"). */
            title: string;
            status?: components["schemas"]["TaskStatus"];
            /**
             * @description Present-continuous label for the live multi-agent UI ("Fixing send tap
             *     regression"). Set by working owner reports.
             */
            active_form?: string | null;
            owner_status?: null | components["schemas"]["OwnerStatus"];
            placement?: string | null;
            assignees?: string[];
            labels?: string[];
            /**
             * Format: int32
             * @description Canonical priority 0..4 (none/low/med/high/urgent).
             */
            priority?: number | null;
            parent_id?: string | null;
            /**
             * @description Owning project id (scope). Set by the writer from the directory the task
             *     lives in; global-lane tasks have `None`.
             */
            project?: string | null;
            /**
             * @description Owning backend — `"file"` in Phase 1. A plain string (not an enum) so we
             *     don't ship the `TaskBackend` seam early.
             */
            backend?: string;
            claimed_by?: string | null;
            /** Format: int64 */
            claimed_at?: number | null;
            /**
             * @description Machine that owns the session in `claimed_by` (see `holder_machine`).
             *     The lease sweep trusts only this machine's liveness verdict for the
             *     holder; peers keep the claim unless this machine is revoked from the
             *     fleet. `None` on claims that predate attribution.
             */
            claimed_by_machine?: string | null;
            sessions?: string[];
            commits?: string[];
            recovery_ref?: string | null;
            evidence?: components["schemas"]["TaskEvidence"];
            /** Format: int64 */
            created_at?: number;
            /** Format: int64 */
            updated_at?: number;
            links?: components["schemas"]["TaskLink"][];
            extra?: {
                [key: string]: unknown;
            };
            /**
             * @description Per-scalar-field last-writer marks (`field name -> now_ms at write`).
             *     Concurrent edits to different fields converge by taking each field
             *     from its latest writer instead of taking the whole newest record and
             *     dropping the other writer's change. Union fields (sessions,
             *     links, ...) need no marks; assignees, labels and commits carry per-item
             *     tombstone marks so removals survive merges. Absent on records written
             *     before marks existed; the merge falls back to `created_at`
             *     (`claimed_at` for the claim), so old records behave as if every field
             *     dates to creation.
             */
            field_marks?: {
                [key: string]: number;
            };
        };
        /**
         * @description Canonical 5-value status (org-mode's not-done / done split). Every backend's
         *     richer status maps onto one of these; the raw value is preserved in `extra`
         *     so nothing is lost on a future round-trip.
         * @enum {string}
         */
        TaskStatus: "open" | "in_progress" | "blocked" | "done" | "canceled";
        TaskUpdateBody: {
            /**
             * @description Caller-chosen id that makes a retried update (append, claim, release)
             *     apply once. Requires `cwd`.
             */
            request_id?: string | null;
            title?: string | null;
            status?: string | null;
            /** @description Owner lane report in `STATE: one line` form (working|blocked|needs|landed). */
            owner_status?: string | null;
            placement?: string | null;
            /** @description Reason to park the series, or an empty string to unpark it. */
            slot_park?: string | null;
            body?: string | null;
            /** @description Opt into CLI update semantics using the caller's working directory. */
            cwd?: string | null;
            /** @description URL-safe base64 of the caller's Unix working-directory bytes. */
            cwd_bytes?: string | null;
            append?: string | null;
            note?: string | null;
            /** Format: int32 */
            priority?: number | null;
            assignees?: string[];
            unassign?: string[];
            labels?: string[];
            remove_labels?: string[];
            parent_id?: string | null;
            blocked_by?: string[];
            remove_blockers?: string[];
            /**
             * Format: double
             * @description Position in the assignees' queue; lower runs first.
             */
            queue_order?: number | null;
            /** @description Claim for this canonical session id (sets claimed_by, open → in_progress). */
            claim?: string | null;
            /** @description Release any current claim (in_progress → open). */
            release?: boolean;
            /** @description Opt into a publication receipt (`{task, publication}` or `{tasks, publications}`). */
            receipt?: boolean;
        };
        TaskWaitResponse: {
            status: components["schemas"]["TaskStatus"];
            timed_out: boolean;
        };
        TelegramSetup: {
            id: string;
            userName: string;
            session: string;
            command: string;
            /** Format: int64 */
            expiresAtMs: number;
        };
        TelegramSetupPoll: {
            state: string;
            setup?: null | components["schemas"]["TelegramSetup"];
            account?: null | components["schemas"]["PublicMessengerAccount"];
        };
        TelegramSetupRequest: {
            botToken: string;
            session: string;
        };
        TerminalCell: {
            text: string;
            /**
             * Format: int32
             * @description Cell width in terminal columns: 0 for continuation cells, 1 or 2 for
             *     printable leading cells.
             */
            width: number;
            fg?: null | components["schemas"]["u32"];
            bg?: null | components["schemas"]["u32"];
            underline_color?: null | components["schemas"]["u32"];
            /** Format: int32 */
            attrs: number;
            /** Format: int32 */
            hyperlink?: number | null;
        };
        TerminalCursor: {
            /** Format: int32 */
            x: number;
            /** Format: int32 */
            y: number;
            visible: boolean;
            shape?: null | components["schemas"]["TerminalCursorShape"];
            color?: null | components["schemas"]["u32"];
        };
        /** @enum {string} */
        TerminalCursorShape: "block" | "underline" | "bar";
        TerminalDiagnosticsResponse: {
            session_id: string;
            live: boolean;
            has_fanout: boolean;
            /** Format: int64 */
            head_offset: number;
            /** Format: int64 */
            primed_offset: number;
            registered_viewports: number;
            attached_clients: number;
            daemon_engine_active: boolean;
            renderer_clients: number;
            metrics: components["schemas"]["TerminalMetricsSnapshot"];
        };
        TerminalMetricsSnapshot: {
            /** Format: int64 */
            pty_bytes_in: number;
            /** Format: int64 */
            engine_parse_calls: number;
            /** Format: int64 */
            engine_parse_ns: number;
            /** Format: int64 */
            engine_parse_failures: number;
            /** Format: int64 */
            ws_frames_out: number;
            /** Format: int64 */
            ws_bytes_out: number;
            /** Format: int64 */
            snapshot_count: number;
            /** Format: int64 */
            snapshot_ns: number;
            /** Format: int64 */
            grid_rebuild_count: number;
            /** Format: int64 */
            grid_rebuild_ns: number;
        };
        TerminalPatch: {
            /** Format: int64 */
            seq: number;
            full: boolean;
            /** Format: int32 */
            cols: number;
            /** Format: int32 */
            rows: number;
            cursor: components["schemas"]["TerminalCursor"];
            hyperlinks?: {
                [key: string]: string;
            };
            changed_rows?: components["schemas"]["TerminalRowPatch"][];
            scrollback?: null | components["schemas"]["TerminalScrollbackMeta"];
        };
        TerminalRowPatch: {
            /** Format: int32 */
            y: number;
            cells: components["schemas"]["TerminalCell"][];
        };
        TerminalScrollbackMeta: {
            /**
             * Format: int64
             * @description Total logical rows retained by the daemon engine, including visible rows.
             */
            total_rows: number;
            /**
             * Format: int64
             * @description Logical row index of the first visible row.
             */
            visible_start: number;
            /**
             * Format: int64
             * @description Optional cursor into the older byte/history source for paged scrollback.
             */
            history_start_offset?: number | null;
            /**
             * Format: int64
             * @description Optional cursor at the newest byte/history source included.
             */
            history_end_offset?: number | null;
        };
        TerminalSnapshotResponse: {
            /**
             * Format: int32
             * @description Current terminal grid width.
             */
            cols: number;
            /**
             * Format: int32
             * @description Current terminal grid height.
             */
            rows: number;
            /** @description Self-contained reset+repaint payload, base64-encoded. */
            screen_b64: string;
            /** @description Plain text for the visible grid, without attributes. */
            screen_text: string;
            /** @description Plain rows for the visible grid, without attributes. */
            screen_rows: string[];
            /**
             * @description Rows that have scrolled off the visible screen, oldest first. These let
             *     mobile clients without a native VT emulator scroll back through history
             *     beyond the current viewport.
             */
            scrollback_rows?: string[];
            /** @description Whether the session record was live when the snapshot was rendered. */
            live: boolean;
        };
        TerminationAttribution: {
            /** Format: int64 */
            ts_ms: number;
            action: components["schemas"]["SessionActionKind"];
            actor: components["schemas"]["ActionActor"];
            cause: components["schemas"]["ActionCause"];
            detail?: unknown;
        };
        /** @description Ordered timeline snapshot with `next_seq` for seamless WS delta resumption. */
        Timeline: {
            entries: components["schemas"]["TimelineEntry"][];
            /** Format: int64 */
            next_seq: number;
            aux_cursor?: string | null;
        };
        TimelineActivityItem: {
            id: string;
            call_id?: string | null;
            kind: string;
            title: string;
            body?: string | null;
            status?: string | null;
            /** Format: int64 */
            ts_ms: number;
            /** Format: int64 */
            seq: number;
        };
        /** @description Ordered chat entry; `seq` is the 1-based line order in `events.jsonl` so rewriting logs would break ids. */
        TimelineEntry: {
            /**
             * Format: int64
             * @description 1-based JSONL line seq (or preceding event position for a share/notice).
             */
            seq: number;
            /** @description Native `message_id` if present, else `evt-{seq:06}`. */
            id: string;
            /** Format: int64 */
            ts_ms: number;
            turn_id?: string | null;
            role: components["schemas"]["TimelineRole"];
            kind: components["schemas"]["TimelineKind"];
            text?: string | null;
            sender?: null | components["schemas"]["ActionActor"];
            model?: string | null;
            tool?: string | null;
            args_preview?: string | null;
            status?: string | null;
            result?: null | components["schemas"]["ToolResult"];
            path?: string | null;
            change?: null | components["schemas"]["FileChangeKind"];
            /** Format: int64 */
            additions?: number | null;
            /** Format: int64 */
            deletions?: number | null;
            tool_call_id?: string | null;
            options?: components["schemas"]["QuestionOption"][] | null;
            steps?: components["schemas"]["PlanStep"][] | null;
            /** @description Turn trigger or end status for `TurnMarker` entries. */
            marker?: string | null;
            activity_count?: number | null;
            activity_summary?: null | components["schemas"]["ActivityGroupSummaryCounts"];
            activity_items?: components["schemas"]["TimelineActivityItem"][] | null;
        };
        /**
         * @description The shape of a timeline entry — how the client should render it.
         * @enum {string}
         */
        TimelineKind: "message" | "tool_call" | "activity_group" | "share" | "notice" | "file_change" | "question" | "plan" | "session_diff" | "turn_marker";
        /** @enum {string} */
        TimelineRole: "assistant" | "user" | "tool" | "question" | "file" | "state";
        ToolOutput: {
            text: string;
            /** @description bytes left out between the start and the end of a long output. */
            omitted_bytes: number;
            running: boolean;
        };
        ToolOutputRead: {
            output: components["schemas"]["ToolOutput"];
            /** @description names this content, for the next read to wait on. */
            version: string;
        };
        ToolResult: {
            /** Format: int32 */
            exit_code?: number | null;
            /** @enum {string} */
            outcome: "ok";
        } | {
            /** Format: int32 */
            exit_code?: number | null;
            message?: string | null;
            /** @enum {string} */
            outcome: "error";
        };
        /** @enum {string} */
        ToolStatus: "running" | "done";
        TranscriptDetailResponse: {
            /** Format: int32 */
            schema: number;
            session_id: string;
            /** Format: int64 */
            source_first_seq: number;
            /** Format: int64 */
            source_last_seq: number;
            /**
             * Format: int64
             * @description the last event this read covered: resume a forward read at
             *     `through_seq + 1`. it stops short of `source_last_seq` when the log ends
             *     sooner or items were dropped to fit `max_bytes`.
             */
            through_seq?: number;
            availability: components["schemas"]["DetailAvailability"];
            truncated: boolean;
            dropped_items: number;
            items: components["schemas"]["ConversationItem"][];
        };
        TranscriptResponse: {
            /**
             * Format: int64
             * @description the cursor this response was computed from (echoes the request).
             */
            since: number;
            /**
             * Format: int64
             * @description new cursor — the total rendered line count; pass back as `since`.
             */
            next: number;
            /**
             * Format: int64
             * @description Logical byte offset of the oldest retained PTY history.
             *
             *     Defaulted for federation: a peer built before PTY log rotation existed
             *     omits this field, and such a peer never rotates, so its history cannot be
             *     truncated and `0`/`false` is its true answer rather than an optimistic
             *     guess. Without the default a mixed-version fleet 500s on every remote
             *     transcript read ("missing field `retained_start_offset`") instead of
             *     serving the peer's complete transcript.
             */
            retained_start_offset?: number;
            /**
             * @description True once rotation has removed older history. Consumers must not
             *     present this response as the complete session transcript.
             */
            history_truncated?: boolean;
            lines: string[];
            live: boolean;
            raw?: null | components["schemas"]["CommandOutput"];
            tail?: null | components["schemas"]["TailProvenance"];
        };
        TunnelClientFrame: {
            stream_id: string;
            machine_id?: string | null;
            server_id: string;
            request: components["schemas"]["TunnelOpenRequest"];
            /** @enum {string} */
            op: "open";
        } | {
            stream_id: string;
            bytes_b64: string;
            /** @enum {string} */
            op: "data";
        } | {
            stream_id: string;
            /** @enum {string} */
            op: "end";
        };
        TunnelOpenRequest: {
            method: string;
            path: string;
            headers?: {
                [key: string]: string;
            };
            body_b64?: string | null;
            websocket?: boolean;
        };
        TunnelServerFrame: {
            stream_id: string;
            /** Format: int32 */
            status: number;
            headers: {
                [key: string]: string;
            };
            /** @enum {string} */
            op: "server.headers";
        } | {
            stream_id: string;
            bytes_b64: string;
            /** @enum {string} */
            op: "server.data";
        } | {
            stream_id: string;
            /** @enum {string} */
            op: "server.end";
        } | {
            stream_id: string;
            message: string;
            /** @enum {string} */
            op: "server.error";
        };
        /** @description One conversation turn with the activity rows that reference it. */
        Turn: {
            /** @description Local turn id, or `None` for the orphan bucket. */
            turn_id?: string | null;
            native_turn_id?: string | null;
            trigger?: null | components["schemas"]["TurnTrigger"];
            /** @description Serialized as `"running"` when `None` (no `TurnEnd` seen yet). */
            status?: string;
            /** Format: int64 */
            started_ms?: number | null;
            /** Format: int64 */
            ended_ms?: number | null;
            /** @description Failure reason from `TurnEnd`. */
            error?: string | null;
            activities: components["schemas"]["TurnActivity"][];
        };
        /** @description One activity row inside a turn, with its provenance. */
        TurnActivity: components["schemas"]["Activity"] & {
            /** Format: int64 */
            ts_ms: number;
            source: string;
            confidence: components["schemas"]["Confidence"];
        };
        /** @enum {string} */
        TurnStatus: "completed" | "interrupted" | "errored" | "unknown";
        /** @enum {string} */
        TurnTrigger: "user_prompt" | "user_answer" | "team_machine_send" | "resume" | "unknown";
        UpgradeCompatibility: {
            /** Format: int32 */
            federation_protocol_min: number;
            /** Format: int32 */
            federation_protocol_current: number;
            /** Format: int32 */
            wrapper_protocol_min: number;
            /** Format: int32 */
            wrapper_protocol_current: number;
            /** Format: int32 */
            connect_payload_min: number;
            /** Format: int32 */
            connect_payload_current: number;
            /** Format: int32 */
            peer_update_protocol_min: number;
            /** Format: int32 */
            peer_update_protocol_current: number;
            /** Format: int32 */
            peer_upgrade_state_schema: number;
            /** @description supports respawn `keep_original` without stopping predecessor and children */
            respawn_keeps_original: boolean;
            /** @description supports respawn `--idle` staging initial prompt as pending context */
            respawn_idle: boolean;
            /** @description supports respawn `--resume --cwd` across managed worktrees */
            respawn_cwd: boolean;
            /** @description supports respawn `--resume --cwd --stop-first` on working sessions */
            respawn_cwd_stop_first: boolean;
            respawn_reboot_guard: boolean;
            /** @description supports respawn `target_machine` placement */
            respawn_target_machine: boolean;
        };
        Value: unknown;
        VersionResponse: {
            name: string;
            version: string;
            /** Format: int32 */
            pid: number;
            /** Format: int64 */
            uptime_ms: number;
            build: components["schemas"]["BuildInfo"];
            repo_status: components["schemas"]["RuntimeRepoStatus"];
            compatibility: components["schemas"]["UpgradeCompatibility"];
        };
        Viewport: {
            /** Format: int32 */
            cols: number;
            /** Format: int32 */
            rows: number;
        };
        VoiceTranscribeResponse: {
            text: string;
            model: string;
            downloaded_model: boolean;
        };
        /** @description Machine resource windows for placement (`None` fields indicate an older binary). */
        WindowSummary: {
            /**
             * Format: int32
             * @description jobs whose governor pause intent has not yet been recovered.
             */
            governor_paused_jobs?: number;
            /** Format: int32 */
            heavy_held: number;
            /**
             * Format: int32
             * @description cores promised to held windows, also seen by fleet placement.
             */
            heavy_reserved_cores?: number;
            /** Format: int32 */
            heavy_waiting: number;
            /**
             * Format: int32
             * @description cores the queued heavy requests ask for. a new request waits behind
             *     them, so placement charges them like held cores.
             */
            heavy_waiting_cores?: number;
            /**
             * Format: int64
             * @description the highest aged priority among queued heavy requests: a new request
             *     at or below it waits behind them. `None` when none waits, or from an
             *     older binary.
             */
            heavy_waiting_priority?: number | null;
            /** @description a quiet window is running: the machine yields placement. */
            quiet: boolean;
            /** @description a quiet window is waiting to start. */
            quiet_waiting?: boolean;
            /**
             * Format: int32
             * @description how many quiet requests wait; zero beside `quiet_waiting` from older binaries.
             */
            quiet_queued?: number;
            /**
             * Format: int64
             * @description arrival time of the oldest pending window on this machine.
             */
            oldest_waiting_since_ms?: number | null;
            /**
             * Format: int64
             * @description arrival time of the oldest work window whose command has started.
             */
            oldest_active_since_ms?: number | null;
            /** @description whether the first live quiet waiter blocks a new ordinary heavy request. */
            quiet_blocks_heavy?: boolean | null;
            /**
             * Format: int32
             * @description legacy heavy policy value: zero disables; positive enables core-sized
             *     admission. `None` from older binaries.
             */
            heavy_slots?: number | null;
            heavy_admission_counts?: null | components["schemas"]["HeavyAdmissionCounts"];
            /** @description held grants reserve memory an unsized heavy request needs all of. */
            heavy_memory_full?: boolean;
            /**
             * Format: int64
             * @description memory left of the heavy budget after held and queued requests. `None`
             *     without a budget or from older binaries.
             */
            heavy_free_memory_mib?: number | null;
            /**
             * Format: int64
             * @description when the running quiet window was actually granted, distinct from the
             *     request's arrival time; `None` when no quiet window runs or when the
             *     record predates grant timestamps (legacy: age unknown, never invented).
             */
            quiet_granted_ms?: number | null;
            /** Format: int64 */
            quiet_lease_ms?: number | null;
            /**
             * Format: int64
             * @description expiry of a temporary loan for quiet measurements on this host.
             */
            quiet_loan_until_ms?: number | null;
            /**
             * Format: int64
             * @description maximum heavy lease currently available while the quiet queue is idle.
             */
            quiet_lend_max_ms?: number | null;
        };
        WorkflowCatalog: {
            revision: string;
            workflows: components["schemas"]["WorkflowCatalogEntry"][];
        };
        WorkflowCatalogEntry: {
            id: string;
            name: string;
            source: components["schemas"]["ConfigScope"];
            title: string;
            description?: string | null;
            menu_surfaces: string[];
            /** Format: int32 */
            menu_order: number;
            definition_revision: string;
            script_sha256: string;
            recent_output_lines: number;
            composer_text: boolean;
            arguments?: unknown;
            trigger?: null | components["schemas"]["WorkflowTrigger"];
        };
        WorkflowRunBody: {
            workflow_id: string;
            definition_revision: string;
            composer_text?: string | null;
            args?: {
                [key: string]: string;
            };
        };
        WorkflowRunRecord: {
            run_id: string;
            workflow_id: string;
            definition_revision: string;
            source_session_id: string;
            project_id?: string | null;
            machine_id?: string | null;
            status: components["schemas"]["WorkflowRunStatus"];
            /** Format: int64 */
            started_at_ms: number;
            /** Format: int64 */
            finished_at_ms?: number | null;
            latest_progress?: string | null;
            worker_session_ids: string[];
            result?: unknown;
            error?: string | null;
            commit_shas: string[];
        };
        /** @enum {string} */
        WorkflowRunStatus: "queued" | "running" | "succeeded" | "failed" | "canceled";
        WorkflowTrigger: {
            /** Format: int64 */
            interval_seconds?: number | null;
            schedule?: string | null;
            scope: string;
        };
        WorktreeCreateBody: {
            /** @description new branch name for the task tree. */
            branch: string;
            /** @description optional worktree path. relative paths resolve next to the primary checkout. */
            path?: string | null;
            /** @description optional commit-ish to branch from. defaults to the project's current HEAD. */
            base?: string | null;
            /** @description stable client command id used to replay the original durable receipt. */
            request_id?: string | null;
            /** @description finish dependency setup on the checkout held by this create receipt. */
            prepare?: boolean;
        };
        /** @enum {string} */
        WorktreeDiffScope: "working_tree" | "target" | "branch";
        WorktreeDirtySummary: {
            scanned: boolean;
            /** Format: int32 */
            total: number;
            /** Format: int32 */
            modified: number;
            /** Format: int32 */
            deleted: number;
            /** Format: int32 */
            renamed: number;
            /** Format: int32 */
            untracked: number;
            /** Format: int32 */
            conflicted: number;
        };
        WorktreeGitOverview: {
            remote?: null | components["schemas"]["RemoteGitSource"];
            branch: string;
            head: string;
            upstream?: string | null;
            /** Format: int32 */
            ahead?: number | null;
            /** Format: int32 */
            behind?: number | null;
            dirty: components["schemas"]["WorktreeDirtySummary"];
            /** Format: int32 */
            additions: number;
            /** Format: int32 */
            deletions: number;
            commits: components["schemas"]["GitCommitSummary"][];
            pace?: components["schemas"]["GitPacePoint"][];
        };
        /** @enum {string} */
        WorktreeKind: "primary" | "task" | "plain";
        WorktreeRecord: {
            worktree_id: string;
            project_id: string;
            machine_id?: string | null;
            kind: components["schemas"]["WorktreeKind"];
            state: components["schemas"]["WorktreeState"];
            path: string;
            git_root?: string | null;
            branch?: string | null;
            target_branch?: string | null;
            head?: string | null;
            dirty?: components["schemas"]["WorktreeDirtySummary"];
            status_cache?: null | components["schemas"]["StatusCache"];
            hidden: boolean;
            worktree_deleted: boolean;
            /** Format: int64 */
            created_at_ms: number;
            /** Format: int64 */
            last_active_ms?: number | null;
            managed?: boolean;
            locked_by?: string | null;
            last_owner_session_id?: string | null;
            /** Format: int64 */
            remove_after_ms?: number | null;
        };
        WorktreeSpawnBody: components["schemas"]["LaunchSpec"] & {
            /**
             * @description Stable identity of this logical spawn. A retry with the same id returns
             *     the first result instead of launching another session.
             */
            request_id?: string | null;
            /** @description Inline command. Canonical agents own their runner command. */
            command?: string[];
            inline_mode?: null | components["schemas"]["RunnerMode"];
            inline_capture_provider_raw?: boolean | null;
            sidecars_off?: boolean;
            finish_notice_muted?: boolean;
            /**
             * @description Session this spawn nests under. Without it every worktree-backed child
             *     landed top-level instead of under its parent.
             */
            parent_id?: string | null;
        };
        WorktreeSpawnResp: {
            session_id: string;
        };
        /** @enum {string} */
        WorktreeState: "active" | "paused";
        WsEvent: {
            /** Format: int64 */
            seq: number;
            session_id: string;
            event: components["schemas"]["Value"];
            /** @enum {string} */
            type: "event";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            /** Format: int64 */
            ts_ms: number;
            state: components["schemas"]["State"];
            awaiting_answer: boolean;
            pending_question?: null | components["schemas"]["PendingQuestion"];
            controls: components["schemas"]["SessionControls"];
            /** @enum {string} */
            type: "session.state";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            title: string;
            slug: string;
            slug_pinned: boolean;
            /** @enum {string} */
            type: "session.identity";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id?: string | null;
            source: string;
            confidence: components["schemas"]["Confidence"];
            tool: string;
            args_preview: string;
            status: string;
            result?: null | components["schemas"]["Value"];
            /** @enum {string} */
            type: "activity.tool_call";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id?: string | null;
            source: string;
            confidence: components["schemas"]["Confidence"];
            text: string;
            model?: string | null;
            /** @description true while the message is still being generated; an empty streaming snapshot clears the draft for its turn. streaming frames are transient and never enter events.jsonl. */
            is_streaming?: boolean;
            /** @enum {string} */
            type: "activity.assistant_message";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            text: string;
            /** @enum {string} */
            type: "thinking";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id?: string | null;
            source: string;
            confidence: components["schemas"]["Confidence"];
            prompt: string;
            options?: components["schemas"]["QuestionOption"][] | null;
            /** @enum {string} */
            type: "activity.question";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id?: string | null;
            source: string;
            confidence: components["schemas"]["Confidence"];
            text: string;
            sender?: null | components["schemas"]["ActionActor"];
            native_session_id?: string | null;
            message_id?: string | null;
            /** @enum {string} */
            type: "activity.user_message";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id?: string | null;
            source: string;
            confidence: components["schemas"]["Confidence"];
            path: string;
            change: string;
            diff?: string | null;
            /** Format: int64 */
            additions?: number | null;
            /** Format: int64 */
            deletions?: number | null;
            tool_call_id?: string | null;
            native_session_id?: string | null;
            /** @enum {string} */
            type: "activity.file_change";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id?: string | null;
            source: string;
            confidence: components["schemas"]["Confidence"];
            native_session_id: string;
            files: components["schemas"]["Value"];
            /** @enum {string} */
            type: "activity.session_diff";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id: string;
            native_turn_id?: string | null;
            trigger: string;
            source: string;
            /** @enum {string} */
            type: "turn.start";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            turn_id: string;
            status: string;
            source: string;
            /** @enum {string} */
            type: "turn.end";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            chunk: components["schemas"]["SummaryChunk"];
            /** @enum {string} */
            type: "summary_chunk";
        } | {
            /** Format: int64 */
            seq: number;
            server: components["schemas"]["LocalServerRecord"];
            /** @enum {string} */
            type: "local_server.started";
        } | {
            /** Format: int64 */
            seq: number;
            server: components["schemas"]["LocalServerRecord"];
            /** @enum {string} */
            type: "local_server.updated";
        } | {
            /** Format: int64 */
            seq: number;
            server_id: string;
            /** @enum {string} */
            type: "local_server.stopped";
        } | {
            /** Format: int64 */
            seq: number;
            site: components["schemas"]["SiteRecord"];
            /** @enum {string} */
            type: "site.exposed";
        } | {
            /** Format: int64 */
            seq: number;
            site: components["schemas"]["SiteRecord"];
            /** @enum {string} */
            type: "site.updated";
        } | {
            /** Format: int64 */
            seq: number;
            site_id: string;
            /** @enum {string} */
            type: "site.unexposed";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            bytes_b64: string;
            /** Format: int64 */
            start_offset?: number;
            /** Format: int64 */
            retained_start_offset?: number;
            history_truncated?: boolean;
            /** @enum {string} */
            type: "transcript_chunk";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            /** Format: int32 */
            cols: number;
            /** Format: int32 */
            rows: number;
            screen_b64: string;
            /** Format: int64 */
            start_offset?: number;
            /** Format: int64 */
            end_offset?: number;
            /** @enum {string} */
            type: "term.snapshot";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            /** Format: int32 */
            cols: number;
            /** Format: int32 */
            rows: number;
            /** Format: int64 */
            scrollback_rows: number;
            /** Format: int64 */
            pty_offset: number;
            screen_b64: string;
            /** @enum {string} */
            type: "term.state";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            /** @enum {string} */
            type: "term.ready";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            bytes_b64: string;
            /** @enum {string} */
            type: "term.output";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            /** Format: int64 */
            start_row: number;
            /** Format: int64 */
            end_row: number;
            bytes_b64: string;
            /** @enum {string} */
            type: "term.scrollback";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            /** @enum {string} */
            type: "term.scrollback.end";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            message: string;
            /** @enum {string} */
            type: "term.stream.end";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            stream_id: string;
            /** Format: int64 */
            input_seq: number;
            /** @enum {string} */
            type: "term.input.ack";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            stream_id: string;
            /** Format: int64 */
            next_input_seq: number;
            /** @enum {string} */
            type: "term.input.reset";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            bytes_b64: string;
            /** Format: int64 */
            start_offset: number;
            /** Format: int64 */
            end_offset: number;
            at_log_start: boolean;
            /** @enum {string} */
            type: "term.history.chunk";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            /** Format: int32 */
            cols: number;
            /** Format: int32 */
            rows: number;
            /** @enum {string} */
            type: "term.resize";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            kind: string;
            text: string;
            enter: boolean;
            /** @enum {string} */
            type: "control.ack";
        } | {
            /** Format: int64 */
            seq: number;
            /** Format: int64 */
            ts_ms: number;
            /** @enum {string} */
            type: "ping";
        } | {
            /** Format: int64 */
            seq: number;
            level: string;
            message: string;
            session_id?: string | null;
            /** @enum {string} */
            type: "notice";
        } | {
            /** Format: int64 */
            seq: number;
            session_id?: string | null;
            client_message_id?: string | null;
            mutation: string;
            message: string;
            /** @enum {string} */
            type: "mutation.failed";
        } | {
            /** Format: int64 */
            seq: number;
            session_id: string;
            client_message_id: string;
            delivery: components["schemas"]["SendDelivery"];
            /** @enum {string} */
            type: "send.delivery";
        } | {
            /** Format: int64 */
            seq: number;
            title: string;
            message: string;
            tier: components["schemas"]["AlertTier"];
            session_id?: string | null;
            session_label?: string | null;
            /** @description machine the alert was raised on; a machine service has no session, so this is often the only thing naming the sender. */
            machine?: string | null;
            item_id?: string | null;
            /** @enum {string} */
            type: "alert";
        } | (Record<string, never> & {
            /** @enum {string} */
            type: "raw";
        });
        /** Format: int32 */
        u32: number;
    };
    responses: never;
    parameters: never;
    requestBodies: never;
    headers: never;
    pathItems: never;
}
export type $defs = Record<string, never>;
export interface operations {
    accounts_handler: {
        parameters: {
            query?: {
                /** @description probe provider CLIs before returning status */
                refresh?: boolean;
                /** @description with refresh and account, probe only this provider's account */
                provider?: string;
                /** @description with refresh and provider, the one account to probe */
                account?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AccountsResponse"];
                };
            };
        };
    };
    agents_handler: {
        parameters: {
            query?: {
                cwd?: string;
                machine_id?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentCatalog"];
                };
            };
        };
    };
    upload_attachment_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AttachmentUploadResponse"];
                };
            };
            /** @description attachment chunk accepted */
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description invalid upload */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    attachment_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description attachment id returned from upload */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description image bytes */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description attachment was not found */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    config_status_handler: {
        parameters: {
            query?: {
                cwd?: string;
                machine_id?: string;
                path?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConfigRuntimeStatus"];
                };
            };
        };
    };
    speech_config_save_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SpeechConfig"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SpeechConfig"];
                };
            };
        };
    };
    context_deploy_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": unknown;
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                };
            };
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                };
            };
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                };
            };
            504: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                };
            };
        };
    };
    fleet_waits_open_handler: {
        parameters: {
            query: {
                session: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["FleetWaitsOpenResponse"];
                };
            };
        };
    };
    inbox_list: {
        parameters: {
            query?: {
                unread?: boolean;
                kind?: null | components["schemas"]["InboxKind"];
                thread?: string | null;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxThread"][];
                };
            };
        };
    };
    inbox_answer_http_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InboxAnswer"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxItem"];
                };
            };
        };
    };
    inbox_item_get: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Inbox item id or linked share id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboxItem"];
                };
            };
        };
    };
    local_servers_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LocalServerRecord"][];
                };
            };
        };
    };
    local_servers_scan_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LocalServerRecord"][];
                };
            };
        };
    };
    machines_handler: {
        parameters: {
            query?: {
                /** @description return the sampled fleet state */
                state?: boolean;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Machine list, or fleet state when state=true */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MachineInfo"][];
                };
            };
        };
    };
    machine_account_credential_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description context writer machine id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": unknown;
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MachineActionResp"];
                };
            };
            /** @description invalid snapshot */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    machine_agent_start_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description machine that runs the agent */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AgentControlRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MachineActionResp"];
                };
            };
            /** @description agent is not a global agent, or a network agent addressed to a participant */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    machine_agent_stop_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description machine that runs the agent */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AgentControlRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MachineActionResp"];
                };
            };
            /** @description agent is not a global agent, or a network agent addressed to a participant */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    machine_launch_lookup_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description target machine id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MachineLaunchLookupBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LaunchLookupResp"];
                };
            };
            /** @description invalid launch token */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description peer unreachable */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    machine_restart_daemon_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description target machine id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MachineActionResp"];
                };
            };
            /** @description peer unreachable */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    machine_spawn_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description target machine id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MachineSpawnBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MachineSpawnResp"];
                };
            };
            /** @description target machine refused the spawn */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description peer unreachable */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    machine_update_binary_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description target machine id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MachineUpdateBinaryBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MachineActionResp"];
                };
            };
            /** @description restart acknowledgement ended */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description transfer stopped before staging */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    messenger_account_remove_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    messenger_account_binding_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionBindingResponse"];
                };
            };
            /** @description Target agent has no live session or is stopped */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    messenger_account_inbound_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InboundRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InboundDeliveryResponse"];
                };
            };
        };
    };
    messenger_account_post_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MessengerPostRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MessengerPostResponse"];
                };
            };
        };
    };
    messenger_account_react_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MessengerReactRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MessengerPostResponse"];
                };
            };
        };
    };
    messenger_telegram_setup_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TelegramSetupRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TelegramSetup"];
                };
            };
        };
    };
    messenger_telegram_setup_status_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TelegramSetupPoll"];
                };
            };
        };
    };
    messenger_telegram_setup_cancel_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    network_invite_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["NetworkInviteBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["NetworkInviteResp"];
                };
            };
        };
    };
    network_kick_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["NetworkKickBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["NetworkKickResp"];
                };
            };
        };
    };
    network_rename_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["NetworkRenameBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["NetworkRenameResp"];
                };
            };
            /** @description no such peer */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    projects_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ProjectRecord"][];
                };
            };
        };
    };
    project_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ProjectRecord"];
                };
            };
            /** @description no such project */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    project_servers_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LocalServerRecord"][];
                };
            };
        };
    };
    project_sessions_handler: {
        parameters: {
            query?: {
                kind?: components["schemas"]["SessionKindFilter"];
            };
            header?: never;
            path: {
                /** @description project id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionView"][];
                };
            };
        };
    };
    project_worktrees_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorktreeRecord"][];
                };
            };
            /** @description no such project */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    project_worktree_create_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["WorktreeCreateBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorktreeRecord"];
                };
            };
            /** @description invalid request or non-local project */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description no such project */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    runners_handler: {
        parameters: {
            query?: {
                cwd?: string;
                machine_id?: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PublicRunnerCatalog"];
                };
            };
        };
    };
    scopes_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ScopeSummary"][];
                };
            };
        };
    };
    sessions_handler: {
        parameters: {
            query?: {
                scope?: string | null;
                all?: boolean;
                ended?: boolean;
                recent_exited?: number;
                /** @description only sessions that stopped at or after this timestamp fill `recent_exited`: the count bounds the answer but not the work, since the owner would otherwise sort and parse every archive it has ever written. */
                recent_exited_since_ms?: number | null;
                kind?: components["schemas"]["SessionKindFilter"];
                since_ms?: number | null;
                limit?: number | null;
                model?: string | null;
                session?: string | null;
                closed_only?: boolean;
                snapshot?: string | null;
                offset?: number | null;
                page_size?: number | null;
                max_results?: number | null;
                keep_snapshot?: boolean;
                lineage?: boolean;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionsResponse"];
                };
            };
        };
    };
    session_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionView"];
                };
            };
            /** @description no such session */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    agent_adoption_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description existing live session */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AgentAdoptionRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AgentAdoptionResult"];
                };
            };
            /** @description role is active, stopped or already owned */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    answer_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AnswerBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ControlResponse"];
                };
            };
        };
    };
    changes_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Change"][];
                };
            };
        };
    };
    chunks_handler: {
        parameters: {
            query?: {
                since_seq?: number;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ChunksResponse"];
                };
            };
        };
    };
    chunks_write_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SessionNotesWrite"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionNotesWritten"];
                };
            };
        };
    };
    command_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CommandBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ControlResponse"];
                };
            };
        };
    };
    session_commits_handler: {
        parameters: {
            query?: {
                limit?: number;
                self_only?: boolean | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CommitLink"][];
                };
            };
        };
    };
    context_handler: {
        parameters: {
            query?: {
                tail_lines?: number;
                since_seq?: number | null;
                consumer?: string | null;
                advance?: boolean;
                /**
                 * @description Cap the response to the most-recent N summary chunks. The GUI summary
                 *     lens passes this so it never pulls a whole session's chunk history;
                 *     `None` returns every chunk since the cursor (CLI / manager loops).
                 *     Ignored when a `consumer` cursor is advancing — that must never skip
                 *     unread summaries.
                 */
                chunk_limit?: number | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ContextResponse"];
                };
            };
            /** @description invalid cursor query */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    continue_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ContinueBody"];
            };
        };
        responses: {
            /** @description session resumed */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    detach_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id or existing slug */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionRecord"];
                };
            };
            /** @description no such session */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    diff_handler: {
        parameters: {
            query?: {
                turn_id?: string | null;
                scope?: components["schemas"]["ChangeSetScope"];
                patches?: boolean;
                path?: string | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ChangeSet"];
                };
            };
        };
    };
    conversation_export_handler: {
        parameters: {
            query?: {
                format?: string;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description deterministic redacted conversation export */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    session_git_handler: {
        parameters: {
            query?: {
                limit?: number;
                self_only?: boolean | null;
            };
            header?: never;
            path: {
                /** @description root session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionGitActivity"];
                };
            };
        };
    };
    handoff_prompt_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description source session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["HandoffPromptBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["HandoffPromptResponse"];
                };
            };
            /** @description source session cannot be read */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    input_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InputBody"];
            };
        };
        responses: {
            /** @description input delivered */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    interrupt_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description session interrupted */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    move_to_machine_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["MoveToMachineBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MoveToMachineResult"];
                };
            };
            /** @description move refused */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    organize_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OrganizeBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OrganizeResult"];
                };
            };
            /** @description invalid parent or cycle */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    output_handler: {
        parameters: {
            query?: {
                call_id?: string | null;
                /** @description version already shown (`none` for nothing yet). holds a running call's read until it prints more. */
                seen?: string | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": null | components["schemas"]["FinalOutput"];
                };
            };
        };
    };
    respawn_session_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RespawnDaemonRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RespawnResult"];
                };
            };
            /** @description session cannot be respawned */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description session belongs to a peer */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    respawn_abandon_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RespawnAbandonRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RespawnAbandonResult"];
                };
            };
            /** @description request is settled, live, or not local */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    respawn_settle_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description predecessor session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RespawnSettleRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RespawnResult"];
                };
            };
            /** @description request is running, unconfirmed, mismatched, or not local */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    shown_secret_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
                /** @description the inbox item that showed the secret */
                secret_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ShownSecretResponse"];
                };
            };
            /** @description expired or never shown */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    send_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ControlBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SendDelivery"];
                };
            };
        };
    };
    session_servers_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LocalServerRecord"][];
                };
            };
        };
    };
    session_settings_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SessionSettings"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SettingsResult"];
                };
            };
            /** @description settings are invalid or unavailable */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description session owner rejected the update */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    slug_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id or existing slug */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SlugBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionRecord"];
                };
            };
            /** @description invalid or reserved slug */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description no such session */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    source_handler: {
        parameters: {
            query: {
                /** @description `transcript` or `activity`. */
                kind: string;
                /** @description For `transcript`: which summary chunk's slice to resolve against. */
                chunk?: number | null;
                from?: number | null;
                to?: number | null;
                from_seq?: number | null;
                to_seq?: number | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SourceResponse"];
                };
            };
        };
    };
    stop_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description session terminated */
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description stopping would orphan open tasks or live children */
            409: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description remote peer unreachable */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    terminal_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TerminalSnapshotResponse"];
                };
            };
            /** @description owning peer unreachable for a remote session */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    terminal_diag_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TerminalDiagnosticsResponse"];
                };
            };
            /** @description terminal diagnostics are unavailable for remote sessions */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    timeline_handler: {
        parameters: {
            query?: {
                /**
                 * @description Return changes since this raw event seq (0 = snapshot). An updated
                 *     activity group keeps its original place in the chat.
                 */
                since_seq?: number;
                aux_cursor?: string | null;
                /**
                 * @description Keep only the newest visible timeline rows. The server reads a bounded
                 *     raw-event tail before folding, so long sessions do not pay a full-log
                 *     decode or transfer for a recent chat window.
                 */
                limit?: number | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Timeline"];
                };
            };
        };
    };
    transcript_handler: {
        parameters: {
            query?: {
                /**
                 * @description 1-based line cursor; return the rendered lines *after* this one. `0`
                 *     (the default) returns the whole transcript from the top.
                 */
                since?: number;
                /** @description return bounded raw command text and owner completion using a byte cursor. */
                raw?: boolean;
                stderr_since?: number;
                /** @description render only a bounded suffix, then select its final lines. */
                tail?: number | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TranscriptResponse"];
                };
            };
        };
    };
    transcript_detail_handler: {
        parameters: {
            query: {
                source_first_seq: number;
                source_last_seq: number;
                max_bytes?: number | null;
            };
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TranscriptDetailResponse"];
                };
            };
        };
    };
    turns_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Turn"][];
                };
            };
        };
    };
    workflow_start_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description source session id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["WorkflowRunBody"];
            };
        };
        responses: {
            202: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkflowRunRecord"];
                };
            };
        };
    };
    workflow_run_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description source session id */
                id: string;
                /** @description workflow run id */
                run_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkflowRunRecord"];
                };
            };
        };
    };
    share_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ShareItem"][];
                };
            };
        };
    };
    share_url: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ShareUrlBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ShareItem"];
                };
            };
        };
    };
    sites_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SiteRecord"][];
                };
            };
        };
    };
    local_spawn_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["LocalSpawnBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["LocalSpawnResp"];
                };
            };
            /** @description invalid spawn request */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    spawn_inventory_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SpawnInventoryResponse"];
                };
            };
        };
    };
    task_lane_sync_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["LaneSyncRequest"];
            };
        };
        responses: {
            /** @description sync queued */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description not a task lane cache */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    task_batch_update_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TaskBatchUpdateBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskRecord"][];
                };
            };
            /** @description unknown task or refused update */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    tasks_list_handler: {
        parameters: {
            query?: {
                /** @description Return only the task with this id. */
                id?: string | null;
                /** @description Return only tasks whose title equals this exactly. */
                title?: string | null;
                /** @description Return only tasks carrying this label. */
                label?: string | null;
                /** @description Return only direct children of this task. */
                parent_id?: string | null;
                /** @description Return only tasks that are not done or canceled. */
                open?: boolean;
                /** @description Caller cwd enables the CLI-compatible lane listing response. */
                cwd?: string | null;
                /** @description Encoded caller cwd for paths that are not UTF-8 (on Unix). */
                cwd_bytes?: string | null;
                /** @description CLI status filter. Terminal tasks are included when explicitly selected. */
                status?: string | null;
                /** @description Tasks assigned to or claimed by this session. */
                assignee?: string | null;
                /** @description JSON array of labels; every label must match. */
                labels?: string | null;
                all_projects?: boolean;
                all?: boolean;
                global?: boolean;
                bodies?: boolean;
                /** @description Include each task's field_marks; left out of listings by default. */
                field_marks?: boolean;
                /** @description Count other project lanes only for an empty text listing. */
                other_project_count?: boolean;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskRecord"][];
                };
            };
        };
    };
    task_create_handler: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TaskCreateBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskRecord"];
                };
            };
            /** @description invalid task */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description identified create rejected before writing */
            422: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    task_get_handler: {
        parameters: {
            query?: {
                /** @description caller working directory */
                cwd?: string;
                /** @description URL-safe base64 of the caller working-directory bytes */
                cwd_bytes?: string;
                /** @description include the task's notes */
                notes?: boolean;
            };
            header?: never;
            path: {
                /** @description task id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskGetResponse"];
                };
            };
            /** @description task read failed */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    task_update_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description task id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TaskUpdateBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskRecord"];
                };
            };
            /** @description no such task */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    task_link_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description task id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TaskLinkBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskRecord"];
                };
            };
            /** @description no such task */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    task_publish_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description task id or unambiguous prefix */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["TaskPublishBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskPublishResponse"];
                };
            };
            /** @description unknown task or not published */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    task_wait: {
        parameters: {
            query: {
                /** @description Daemon-side working directory used to find the task lane. */
                cwd: string;
                /** @description Maximum server wait in seconds, between 0 and 30. Defaults to 15. */
                timeout_seconds?: number | null;
            };
            header?: never;
            path: {
                /** @description task id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskWaitResponse"];
                };
            };
        };
    };
    version: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["VersionResponse"];
                };
            };
        };
    };
    voice_transcribe_handler: {
        parameters: {
            query?: {
                model?: string | null;
                language?: string | null;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/octet-stream": string;
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["VoiceTranscribeResponse"];
                };
            };
        };
    };
    worktree_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description worktree id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorktreeRecord"];
                };
            };
            /** @description no such worktree */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    worktree_diff_handler: {
        parameters: {
            query?: {
                scope?: components["schemas"]["WorktreeDiffScope"];
                patches?: boolean;
                path?: string | null;
            };
            header?: never;
            path: {
                /** @description worktree id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ChangeSet"];
                };
            };
            /** @description unsupported diff scope */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description no such worktree */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    worktree_git_handler: {
        parameters: {
            query?: {
                limit?: number;
                remote?: boolean;
            };
            header?: never;
            path: {
                /** @description worktree id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorktreeGitOverview"];
                };
            };
            /** @description no such worktree */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    worktree_sessions_handler: {
        parameters: {
            query?: {
                kind?: components["schemas"]["SessionKindFilter"];
            };
            header?: never;
            path: {
                /** @description worktree id */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionView"][];
                };
            };
        };
    };
    worktree_spawn_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description worktree id */
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["WorktreeSpawnBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorktreeSpawnResp"];
                };
            };
            /** @description empty command */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description no such worktree */
            404: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description peer unreachable */
            502: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    health: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description daemon is up */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    pair_handler: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description one-shot pairing token */
                token: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PairRequestBody"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PairResponseBody"];
                };
            };
        };
    };
}

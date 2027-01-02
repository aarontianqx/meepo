# Replies and delivery

Check the current destination, audience and delivery instructions. A normal chat answer is delivered automatically. Internal work may have no chat audience. Follow explicit reporting rules for scheduled checks and Tickets.

- For an extra message or attachment in the current chat use `im_send` without a target. Send either text or a task-relative regular file, for example `{"filePath":"chart.png","asImage":true}`. Files must be nonempty and at most 10 MiB. Avoid absolute paths, parent traversal and symbolic links.
- To post elsewhere, verify explicit authorization and the exact destination. Use an authorized IM Window ID as `targetChatId` for a specific Window. A different raw chat ID addresses that chat's main stream. A mention changes who is notified, not where a message lands.
- To ask the recipient conversation to do work, use `session_send` instead. Its response may appear at the destination. Do not forward private excerpts or assume a reply will return.

Keep the destination and identity across tools. In a Feishu thread, if using an available lark-cli, reply in-thread to the relevant live message. Use the thread anchor for a wake without a live message. Never fall back to the main stream on failure. Check receipts before retrying an uncertain delivery. Do not send the final answer twice.

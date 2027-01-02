# Send progress from a task

Copy the file for your language next to the script. Run the script under
`clx run` or a compatible mise task. Use public labels and counters only.
Nested calls inherit the current activity. Python and Node use the inherited
descriptor on Unix or a local mailslot on Windows. Write short messages
because a complete record, including its newline, must fit in 512 bytes.

```python
from clx import activity

with activity("Index", total=2) as job:
    job.advance()
    with activity("Write pages") as pages:
        pages.message("Writing", cached=4)
    job.advance()
```

```js
import { activity } from './clx.mjs'
await activity('Index', async job => {
  job.advance()
  await activity('Write pages', pages => pages.message('Writing', { cached: 4 }))
  job.advance()
}, { total: 2 })
```

```sh
. ./clx.sh
clx_activity "Index" ./index.sh
```

The shell function uses the installed `clx` helpers. Without a compatible
host it runs the command directly. Use `job.blocked("auth")` and
`job.resume()` only when the application itself handles the prompt.
When spawning from Node on Unix, explicitly pass the progress descriptor in
the child process's `stdio`. A child whose descriptor was closed cannot report.

Send milestones instead of an event for each iteration of a tight loop.
Node on Linux opens a separate nonblocking writer through procfs when
available. On other Unix hosts, it uses a short-lived POSIX shell for
each write with a 100 ms timeout. This keeps a stalled display from
blocking the command indefinitely or changing a sibling’s pipe settings.

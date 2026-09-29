# UI responsiveness

- Keep filesystem walks, process waits, file reads, syntax parsing, and filtering over unbounded collections off the terminal event loop.
- Put such work behind `WorkerPermit`, using `WorkerJob` for one result or `StreamJob` for bounded batches. Cancel obsolete jobs when input changes.
- In the event loop, handle only bounded updates and render only rows visible in the viewport.
- When changing picker or preview work, test with a large project listing and check that typing remains responsive while results arrive.

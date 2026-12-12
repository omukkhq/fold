## Task template

Write the description of every task in this form:

- A summary paragraph that says what the task delivers.
- **Refs**: the documents, tasks and code the worker must read, and the existing helpers, components and patterns the work must build on.
- **Scope**: what to build, with the files or modules. For a bug, name the class of the defect and ask the worker to search for every instance of it.
- **Out of scope**: what belongs to other tasks.
- **Acceptance**: the checks that show the task is done, each one testable. A bug task has a line that shows the search for every instance of the defect. A task at a trust boundary (rights, sessions, paths, commands, queries, untrusted input, secrets, uploads, URLs or text a model reads) has a line that names the abuse case and a test of it that fails on the old code.
- **How to do it** (every task of kind `human`, and only those): numbered steps that a person can follow without reading the code. Each step names one action, where to do it and what the person sees when it works. When the steps need a script or a tool, an agent task builds it first, and the human task needs that task.
- **Decisions** (optional, always last): one entry for each decision a person gave after the task was written, in the form the `fold` skill's `REFERENCE.md` gives. The Scope and Acceptance text already says the decided value.

Before you publish a task or send a request draft, read the project's own decision records (such as a decisions file or ADRs): Scope and Acceptance agree with them and related decisions, or name the decision they change and who changed it.

Write dependencies as edges (`needs` or `add_dependency`), never only as text.

-- The omp session of the assignment that an omp process opened and registered, so a later start of the same session resumes it and a session that was never opened starts fresh. A move to new role settings keeps it; a change of session makes it stale.
ALTER TABLE worker_processes ADD COLUMN omp_registered_session TEXT
    CONSTRAINT worker_processes_omp_registered_session CHECK (omp_registered_session <> '');

// Runs `work` once at a time. Calls made during a run share one more run after it,
// so a slow answer cannot make them pile up.
export function once(work) {
  let running = null;
  let again = false;
  return function call() {
    if (running) {
      again = true;
      return running;
    }
    running = (async () => {
      try {
        do {
          again = false;
          await work();
        } while (again);
      } finally {
        running = null;
      }
    })();
    return running;
  };
}

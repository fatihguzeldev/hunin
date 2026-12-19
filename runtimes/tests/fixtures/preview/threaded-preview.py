import cProfile
import json
import threading


def worker_pixels(result):
    result["worker"] = threading.get_ident()
    result["pixels"] = [((value * 3 + 7) ^ value) & 255 for value in range(32)]


def run():
    result = {"caller": threading.get_ident()}
    worker = threading.Thread(target=worker_pixels, args=(result,))
    worker.start()
    worker.join()
    return result


if __name__ == "__main__":
    profiler = cProfile.Profile()
    result = profiler.runcall(run)
    assert result["caller"] != result["worker"]
    print(
        json.dumps(
            sum(
                entry.callcount
                for entry in profiler.getstats()
                if entry.code is worker_pixels.__code__
            )
        )
    )

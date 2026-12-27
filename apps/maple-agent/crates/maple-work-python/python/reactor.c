// Work's pinned, single-threaded WASI build only. Return all the way to
// the host between cells. Never try to persist an engine stack or a call
// suspended inside a host operation.
#include <Python.h>
#include <wasi/api.h>

static PyObject *run;

__attribute__((export_name("boot"))) void boot(void) {
    size_t argc, size;
    if (run || __wasi_args_sizes_get(&argc, &size) || argc < 2)
        __builtin_trap();
    char **argv = calloc(argc + 1, sizeof(char *));
    char *args = malloc(size);
    if (!argv || !args || __wasi_args_get((uint8_t **)argv, (uint8_t *)args))
        __builtin_trap();

    PyConfig config;
    PyConfig_InitPythonConfig(&config);
    if (PyStatus_Exception(PyConfig_SetBytesArgv(&config, (int)argc, argv)) ||
        PyStatus_Exception(Py_InitializeFromConfig(&config)))
        __builtin_trap();
    PyConfig_Clear(&config);

    // The last two arguments are the worker and maple module sources.
    // Keep the worker's globals separate from the cell's __main__.
    PyObject *scope = PyDict_New();
    if (!scope)
        __builtin_trap();
    PyObject *result = PyRun_String(argv[argc - 2], Py_file_input, scope, scope);
    if (!result || PyDict_GetItemStringRef(scope, "run_cell", &run) != 1)
        __builtin_trap();
    Py_DECREF(result);
    Py_DECREF(scope);
    free(args);
    free(argv);
}

__attribute__((export_name("cell"))) void cell(void) {
    PyObject *result = PyObject_CallNoArgs(run);
    if (!result)
        __builtin_trap();
    Py_DECREF(result);
}

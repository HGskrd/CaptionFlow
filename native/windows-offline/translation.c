#include "llama.h"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { CONTEXT_TOKENS = 2048, OUTPUT_TOKENS = 160 };
typedef struct {
    struct llama_model *model;
    struct llama_context *context;
    const struct llama_vocab *vocab;
    struct llama_sampler *sampler;
    int remaining;
} Translator;

__declspec(dllexport) void cf_llama_close(Translator *state) {
    if (!state) return;
    if (state->sampler) llama_sampler_free(state->sampler);
    if (state->context) llama_free(state->context);
    if (state->model) llama_model_free(state->model);
    llama_backend_free();
    free(state);
}

__declspec(dllexport) Translator *cf_llama_open(const char *path, const char *backend_path, int layers, int threads) {
    Translator *state = calloc(1, sizeof(*state));
    if (!state) return NULL;
    ggml_backend_load_all_from_path(backend_path);
    llama_backend_init();
    struct llama_model_params model_params = llama_model_default_params();
    model_params.n_gpu_layers = layers;
    if (!layers) {
        static ggml_backend_dev_t cpu_only[] = {NULL};
        model_params.devices = cpu_only;
    }
    state->model = llama_model_load_from_file(path, model_params);
    if (state->model) {
        struct llama_context_params params = llama_context_default_params();
        params.n_ctx = CONTEXT_TOKENS;
        params.n_batch = CONTEXT_TOKENS;
        params.n_threads = threads;
        params.n_threads_batch = threads;
        state->context = llama_init_from_model(state->model, params);
    }
    if (!state->context) {
        cf_llama_close(state);
        return NULL;
    }
    state->vocab = llama_model_get_vocab(state->model);
    return state;
}

__declspec(dllexport) int cf_llama_prompt(Translator *state, const char *instruction) {
    // Apply the GGUF's Hunyuan chat template, as the standard translator does.
    const char *template = llama_model_chat_template(state->model, NULL);
    struct llama_chat_message message = {"user", instruction};
    if (!template) return -1;
    int size = llama_chat_apply_template(template, &message, 1, true, NULL, 0);
    if (size <= 0 || size > 65536) return -1;
    char *prompt = malloc(size + 1);
    if (!prompt) return -1;
    int written = llama_chat_apply_template(template, &message, 1, true, prompt, size + 1);
    llama_token tokens[CONTEXT_TOKENS - OUTPUT_TOKENS];
    int count = written == size
        ? llama_tokenize(state->vocab, prompt, size, tokens, sizeof(tokens) / sizeof(*tokens), true, true)
        : -1;
    free(prompt);
    if (count <= 0) return -1;

    llama_memory_clear(llama_get_memory(state->context), true);
    if (state->sampler) llama_sampler_free(state->sampler);
    state->sampler = llama_sampler_chain_init(llama_sampler_chain_default_params());
    int vocabulary = llama_vocab_n_tokens(state->vocab);
    llama_sampler_chain_add(state->sampler, llama_sampler_init_penalties(vocabulary, 64, 1.05f, 0.0f, 0.0f));
    llama_sampler_chain_add(state->sampler, llama_sampler_init_top_k(20));
    llama_sampler_chain_add(state->sampler, llama_sampler_init_top_p(0.6f, 1));
    llama_sampler_chain_add(state->sampler, llama_sampler_init_temp(0.7f));
    llama_sampler_chain_add(state->sampler, llama_sampler_init_dist(42));
    // Repetition penalties include the prompt, as in the server sampler.
    for (int i = 0; i < count; i++) llama_sampler_accept(state->sampler, tokens[i]);
    state->remaining = OUTPUT_TOKENS;
    return llama_decode(state->context, llama_batch_get_one(tokens, count));
}

__declspec(dllexport) int cf_llama_next(Translator *state, char *text, int capacity) {
    if (state->remaining-- <= 0) return -2;
    llama_token token = llama_sampler_sample(state->sampler, state->context, -1);
    if (llama_vocab_is_eog(state->vocab, token)) return -2;
    int size = llama_token_to_piece(state->vocab, token, text, capacity, 0, false);
    if (size < 0 || llama_decode(state->context, llama_batch_get_one(&token, 1)) != 0) return -1;
    return size;
}

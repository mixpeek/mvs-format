"""LangChain's own conformance suite for vector stores (langchain-tests), run against MVSVectorStore, plus search over
a namespace written the way Mixpeek writes one."""

import pytest

pytest.importorskip("langchain_core")
lt = pytest.importorskip("langchain_tests.integration_tests")

from langchain_core.embeddings import Embeddings  # noqa: E402

import mvs  # noqa: E402
from mvs.langchain import MVSVectorStore  # noqa: E402


class TestMVSVectorStore(lt.VectorStoreIntegrationTests):
    @pytest.fixture()
    def vectorstore(self, tmp_path):
        yield MVSVectorStore(tmp_path, self.get_embeddings())


class Words(Embeddings):
    """A bag of words over a fixed vocabulary, so the nearest document is known."""

    VOCAB = ["dog", "cat", "sleeps", "bread", "tomato", "oven"]

    def _e(self, t):
        return [float(t.lower().count(w)) + 1e-3 for w in self.VOCAB]

    def embed_documents(self, texts):
        return [self._e(t) for t in texts]

    def embed_query(self, text):
        return self._e(text)


def test_search_a_namespace_written_like_mixpeek(tmp_path):
    w = mvs.open(tmp_path).writer("ns_mx")
    e = Words()
    for i, (col, text) in enumerate([("col_a", "the dog sleeps"), ("col_a", "bread in the oven"),
                                     ("col_b", "the cat sleeps"), ("col_a", "tomato bread")]):
        w.upsert(f"p{i}", {"document_id": f"doc_{i}", "collection_id": col, "text": text, "lang": "en",
                           "metadata": {"source": f"s{i}"}, "_internal": {"collection_name": col}},
                 {"text_extractor_v1_embedding": e.embed_query(text)})
    w.commit()
    store = MVSVectorStore(tmp_path, e, namespace="ns_mx", vector="text_extractor_v1_embedding", collection="col_a")
    hits = store.similarity_search_with_score("sleeping dog", k=2)
    assert [d.page_content for d, _ in hits] == ["the dog sleeps", "bread in the oven"]
    d = hits[0][0]
    assert d.id == "doc_0" and d.metadata == {"source": "s0", "lang": "en"}
    assert [x.page_content for x in store.get_by_ids(["doc_3", "doc_2"])] == ["tomato bread"]  # doc_2 is col_b
    assert [x.page_content for x in store.similarity_search("bread", k=3, filter={"source": "s3"})] == ["tomato bread"]
    docs = store.as_retriever(search_kwargs={"k": 1}).invoke("oven")
    assert docs[0].page_content == "bread in the oven"


def test_object_storage_is_read_only(tmp_path):
    store = MVSVectorStore("gs://bucket/mvs", Words(), namespace="ns_x")
    with pytest.raises(mvs.MvsError):
        store.add_texts(["x"])

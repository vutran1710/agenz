Research these questions:
{% for q in first_of($fact_check.gaps, $plan.questions) %}- {{ q }}
{% endfor %}

For each one, use web_search to find sources and fetch_page to read the most
promising ones. Answer in 3 to 5 sentences, citing the URLs you used inline.
Return one entry per question: the question, the answer and the URLs.

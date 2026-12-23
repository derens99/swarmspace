from ledgerkit.text import slugify
assert slugify("Hello World") == "hello-world"
assert slugify("  Hello,   World!  ") == "hello-world", slugify("  Hello,   World!  ")
assert slugify("a--b__c") == "a-b-c", slugify("a--b__c")
assert slugify("Crème Brûlée") == "creme-brulee", slugify("Crème Brûlée")
assert slugify("!!!") == "", repr(slugify("!!!"))
